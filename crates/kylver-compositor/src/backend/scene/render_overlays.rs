// SPDX-License-Identifier: MIT

//! Wallpaper, Overview v2 chrome/cards/HUDs, visual bell, IME popups, DnD icon, and pointer cursor
//! scene item emitters for Stage B frame composition.

use std::{collections::HashMap, time::Instant};

use kylver_core::{OverviewCardGeometry, Rect, SECTION_HEADER_GAP, SECTION_HEADER_HEIGHT};
use kylver_gpu::{DecorationSurfaceId, SceneItem, SceneQuad, SceneTextureKey};
use kylver_tokens::hdr::{HdrContentConfig, SurfaceColorOverride};
use smithay::{
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    utils::{IsAlive, Logical, Point},
    wayland::compositor::with_states,
};

use crate::{
    color_management::{SurfaceAlphaMode, SurfaceColorRepresentation},
    ssd_input::SsdCursorIcon,
    state::KylverState,
};

use super::{
    cursor::push_software_cursor_item,
    decorations_quads::{DecorationSubquadSpec, push_decoration_subquad_item},
    hdr_resolve::{OutputHdrFrameState, resolve_ime_parent_window_id},
    output_viewport::OutputSceneViewport,
    output_wallpapers::WallpaperDrawLayer,
    quads::{clip_rect_with_uv, push_surface_tree_items_with_hdr, screen_pose},
    types::{
        OVERVIEW_SCRIM_COLOR, OverviewCardRenderPlan, OverviewSectionRenderPlan,
        SyncedSurfaceBuffers, VISUAL_BELL_FLASH_MAX_ALPHA,
    },
    window_layout::OrderedVisibleWindow,
};

/// Borrowed overview geometry and decoration caches for emitting overview layers.
pub(super) struct OverviewEmitCtx<'a> {
    pub(super) state: &'a KylverState,
    pub(super) viewport: &'a OutputSceneViewport,
    pub(super) deco_view_ids: &'a HashMap<DecorationSurfaceId, (u64, u64)>,
    pub(super) section_plans: &'a [OverviewSectionRenderPlan],
    pub(super) card_plans: &'a [OverviewCardRenderPlan],
    pub(super) filter_bar: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) empty_state: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) target_strip: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) overview_active: bool,
    pub(super) isolating_window: bool,
    pub(super) has_filter_bar: bool,
    pub(super) top_inset: i32,
    pub(super) avail_top: f32,
    pub(super) scroll: (f32, f32),
    pub(super) viewport_clip: Option<Rect>,
}

/// Emits Layer 0 compositor-native desktop wallpaper crossfade quads.
pub(super) fn emit_wallpaper_layer(
    items: &mut Vec<SceneItem<'_>>,
    wallpaper_draws: &[WallpaperDrawLayer],
    src_logical_size: [f32; 2],
    hdr_ctx: &OutputHdrFrameState,
) {
    let rect = Rect::new(0.0, 0.0, src_logical_size[0], src_logical_size[1]);
    let straight_repr = SurfaceColorRepresentation {
        alpha_mode: SurfaceAlphaMode::Straight,
        ..SurfaceColorRepresentation::default()
    };
    let auto_cfg = Some((
        hdr_ctx.default_sdr,
        HdrContentConfig {
            color_override: SurfaceColorOverride::Auto,
            ..hdr_ctx.default_hdr
        },
    ));
    for layer in wallpaper_draws {
        let mut quad = SceneQuad::new(screen_pose(rect, layer.alpha));
        quad.flags.straight_alpha = true;
        if let Some(desc) = layer.hdr_color_desc {
            quad.color_uniforms = hdr_ctx
                .resolve_color_and_icc_from_meta(auto_cfg, Some(desc), straight_repr, false)
                .uniforms;
        }
        items.push(SceneItem::TexturedQuad {
            texture: SceneTextureKey::ShmBuffer(layer.buffer_id),
            quad,
        });
    }
}

fn push_overview_deco_quad(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &OverviewEmitCtx<'_>,
    surface: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    dst_and_clip: (Rect, f32, Option<Rect>),
) {
    let Some((surf_id, cw, ch, tw, th)) = surface else {
        return;
    };
    let Some(&(ext_id, _)) = ctx.deco_view_ids.get(&surf_id) else {
        return;
    };
    let cw_f = cw.max(1) as f32;
    let ch_f = ch.max(1) as f32;
    push_decoration_subquad_item(
        items,
        DecorationSubquadSpec {
            external_view_id: ext_id,
            src_uv: Rect::new(0.0, 0.0, cw_f / tw.max(1) as f32, ch_f / th.max(1) as f32),
            dst_rect: dst_and_clip.0,
            alpha: dst_and_clip.1,
            parent_pose: None,
            viewport_clip: dst_and_clip.2,
        },
    );
}

fn emit_visible_section_quad(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &OverviewEmitCtx<'_>,
    surface: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    origin_and_max_w: (f32, f32, f32),
) {
    let Some((_, cw, ch, _, _)) = surface else {
        return;
    };
    let (x, y, max_w) = origin_and_max_w;
    let ch_f = ch.max(1) as f32;
    if y + ch_f <= ctx.avail_top || y >= ctx.viewport.src_logical_size[1] {
        return;
    }
    let dst = Rect::new(x, y, (cw.max(1) as f32).min(max_w), ch_f);
    push_overview_deco_quad(items, ctx, surface, (dst, 1.0, ctx.viewport_clip));
}

fn emit_overview_sections(items: &mut Vec<SceneItem<'_>>, ctx: &OverviewEmitCtx<'_>) {
    let ov = ctx.state.core.overview();
    for (sec, plan) in ov.sections.iter().zip(ctx.section_plans.iter()) {
        let hdr_x = sec.rect.x - ctx.viewport.src_origin.0 - ctx.scroll.0;
        let hdr_y = sec.rect.y - ctx.viewport.src_origin.1 - ctx.scroll.1;
        emit_visible_section_quad(items, ctx, plan.header, (hdr_x, hdr_y, sec.rect.width));
        if sec.is_empty_placeholder {
            let hint_y = hdr_y + SECTION_HEADER_HEIGHT + SECTION_HEADER_GAP;
            emit_visible_section_quad(items, ctx, plan.empty_hint, (hdr_x, hint_y, sec.rect.width));
        }
    }
}

fn emit_ghost_icon_quad(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &OverviewEmitCtx<'_>,
    card: &OverviewCardGeometry,
    icon: (u64, u32, u32),
) {
    let (icon_view_id, iw, ih) = icon;
    let slot_w = card.visual_rect.width.max(1.0);
    let slot_h = card.visual_rect.height.max(1.0);
    let src_w = iw.max(1) as f32;
    let src_h = ih.max(1) as f32;
    let fit_scale = (slot_w / src_w).min(slot_h / src_h);
    let draw_w = (src_w * fit_scale).max(1.0);
    let draw_h = (src_h * fit_scale).max(1.0);
    let slot_x = card.visual_rect.x - ctx.viewport.src_origin.0 - ctx.scroll.0;
    let slot_y = card.visual_rect.y - ctx.viewport.src_origin.1 - ctx.scroll.1;
    let icon_rect = Rect::new(
        slot_x + (slot_w - draw_w) * 0.5,
        slot_y + (slot_h - draw_h) * 0.5,
        draw_w,
        draw_h,
    );
    let full_uv = Rect::new(0.0, 0.0, 1.0, 1.0);
    let clipped = match ctx.viewport_clip {
        Some(vp) => clip_rect_with_uv(icon_rect, full_uv, vp),
        None => Some((icon_rect, full_uv)),
    };
    if let Some((final_rect, final_uv)) = clipped {
        let mut quad = SceneQuad::new(screen_pose(final_rect, 1.0));
        quad.uv_rect = final_uv;
        quad.flags.straight_alpha = true;
        items.push(SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(icon_view_id),
            quad,
        });
    }
}

fn emit_single_overview_card_frame(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &OverviewEmitCtx<'_>,
    card: &OverviewCardGeometry,
    plan: &OverviewCardRenderPlan,
) {
    let Some((surf_id, ..)) = plan.frame else {
        return;
    };
    if !ctx.deco_view_ids.contains_key(&surf_id) {
        return;
    }
    let cell_rect = Rect::new(
        card.cell_rect.x - ctx.viewport.src_origin.0 - ctx.scroll.0,
        card.cell_rect.y - ctx.viewport.src_origin.1 - ctx.scroll.1,
        card.cell_rect.width,
        card.cell_rect.height,
    );
    if cell_rect.y + cell_rect.height <= ctx.avail_top
        || cell_rect.y >= ctx.viewport.src_logical_size[1]
    {
        return;
    }
    push_overview_deco_quad(items, ctx, plan.frame, (cell_rect, 1.0, ctx.viewport_clip));
    if let Some(icon) = plan.ghost_icon_view {
        emit_ghost_icon_quad(items, ctx, card, icon);
    }
}

fn emit_overview_card_frames(items: &mut Vec<SceneItem<'_>>, ctx: &OverviewEmitCtx<'_>) {
    let ov = ctx.state.core.overview();
    for pass_selected in [false, true] {
        for (card, plan) in ov.cards.iter().zip(ctx.card_plans.iter()) {
            if card.selected == pass_selected {
                emit_single_overview_card_frame(items, ctx, card, plan);
            }
        }
    }
}

/// Emits Layer 2b (overview backdrop scrim), Layer 2c (section headers), and Layer 2d (card frames
/// and ghost PNG icons).
pub(super) fn emit_overview_backdrop_and_stage(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &OverviewEmitCtx<'_>,
) {
    if !ctx.overview_active || ctx.isolating_window {
        return;
    }
    let [src_logical_w, src_logical_h] = ctx.viewport.src_logical_size;
    items.push(SceneItem::SolidRect {
        pose: screen_pose(Rect::new(0.0, 0.0, src_logical_w, src_logical_h), 1.0),
        corner_radius_px: 0.0,
        color: OVERVIEW_SCRIM_COLOR,
        clip_rect: None,
        color_uniforms: None,
    });
    emit_overview_sections(items, ctx);
    emit_overview_card_frames(items, ctx);
}

fn emit_single_overview_card_label(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &OverviewEmitCtx<'_>,
    card_and_plan: (&OverviewCardGeometry, &OverviewCardRenderPlan),
    ordered_windows: &[OrderedVisibleWindow],
) {
    let (card, plan) = card_and_plan;
    let Some((_, lw, lh, _, _)) = plan.label else {
        return;
    };
    let card_label_x = card.label_rect.x - ctx.viewport.src_origin.0 - ctx.scroll.0;
    let card_label_y = card.label_rect.y - ctx.viewport.src_origin.1 - ctx.scroll.1;
    let lw_f = lw.max(1) as f32;
    let lh_f = lh.max(1) as f32;
    if card_label_y + lh_f <= ctx.avail_top || card_label_y >= ctx.viewport.src_logical_size[1] {
        return;
    }
    let label_rect = Rect::new(
        card_label_x + (card.label_rect.width - lw_f) * 0.5,
        card_label_y,
        lw_f,
        lh_f,
    );
    let alpha = card.window_id().map_or(1.0, |wid| {
        ordered_windows
            .iter()
            .find(|w| w.id == wid)
            .map_or(0.0, |w| w.pose.opacity)
    });
    push_overview_deco_quad(
        items,
        ctx,
        plan.label,
        (label_rect, alpha, ctx.viewport_clip),
    );
}

/// Emits Layer 3e-1 underneath overview label pills aligned beneath each card's cell rect.
pub(super) fn emit_overview_card_labels(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &OverviewEmitCtx<'_>,
    ordered_windows: &[OrderedVisibleWindow],
) {
    if !ctx.overview_active || ctx.isolating_window {
        return;
    }
    let ov = ctx.state.core.overview();
    for pass_selected in [false, true] {
        for (card, plan) in ov.cards.iter().zip(ctx.card_plans.iter()) {
            if card.selected == pass_selected {
                emit_single_overview_card_label(items, ctx, (card, plan), ordered_windows);
            }
        }
    }
}

fn emit_visual_bell_flash(items: &mut Vec<SceneItem<'_>>, ctx: &OverviewEmitCtx<'_>) {
    let can_bell = !ctx.isolating_window && !ctx.state.core.is_locked();
    if !can_bell || ctx.state.last_visual_bell().is_none() {
        return;
    }
    let bell_alpha = ctx.state.visual_bell_alpha(Instant::now());
    if bell_alpha > 0.0 {
        let [w, h] = ctx.viewport.src_logical_size;
        items.push(SceneItem::SolidRect {
            pose: screen_pose(Rect::new(0.0, 0.0, w, h), 1.0),
            corner_radius_px: 0.0,
            color: [1.0, 1.0, 1.0, bell_alpha * VISUAL_BELL_FLASH_MAX_ALPHA],
            clip_rect: None,
            color_uniforms: None,
        });
    }
}

fn emit_overview_filter_bar_hud(items: &mut Vec<SceneItem<'_>>, ctx: &OverviewEmitCtx<'_>) {
    let Some((_, bar_w, bar_h, _, _)) = ctx.filter_bar else {
        return;
    };
    let bw = bar_w.max(1) as f32;
    let bh = bar_h.max(1) as f32;
    let bar_rect = crate::state::overview::overview_filter_bar_rect(
        crate::state::overview::OverviewBarPlacement {
            viewport_w: ctx.viewport.src_logical_size[0],
            top_inset: ctx.top_inset,
            bar_w: bw,
            bar_h: bh,
        },
    );
    push_overview_deco_quad(items, ctx, ctx.filter_bar, (bar_rect, 1.0, None));
}

fn emit_overview_empty_state_hud(items: &mut Vec<SceneItem<'_>>, ctx: &OverviewEmitCtx<'_>) {
    let ov = ctx.state.core.overview();
    if !ov.is_filtered() || !ov.filtered_items.is_empty() {
        return;
    }
    let Some((_, empty_w, empty_h, _, _)) = ctx.empty_state else {
        return;
    };
    let [src_logical_w, src_logical_h] = ctx.viewport.src_logical_size;
    let empty_rect = crate::state::overview::overview_empty_state_rect(
        crate::state::overview::OverviewEmptyStatePlacement {
            viewport_w: src_logical_w,
            viewport_h: src_logical_h,
            avail_top: ctx.avail_top,
            empty_w: empty_w.max(1) as f32,
            empty_h: empty_h.max(1) as f32,
        },
    );
    push_overview_deco_quad(items, ctx, ctx.empty_state, (empty_rect, 1.0, None));
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct OverviewStripPlacement {
    pub(crate) viewport_w: f32,
    pub(crate) viewport_h: f32,
    pub(crate) avail_top: f32,
    pub(crate) strip_w: f32,
    pub(crate) strip_h: f32,
}

pub(crate) fn overview_target_strip_rect(placement: OverviewStripPlacement) -> Rect {
    Rect::new(
        (placement.viewport_w - placement.strip_w) * 0.5,
        (placement.viewport_h
            - placement.strip_h
            - kylver_core::OVERVIEW_TARGET_STRIP_BOTTOM_MARGIN as f32)
            .max(placement.avail_top),
        placement.strip_w,
        placement.strip_h,
    )
}

fn emit_overview_target_strip_hud(items: &mut Vec<SceneItem<'_>>, ctx: &OverviewEmitCtx<'_>) {
    let Some((_, strip_w, strip_h, _, _)) = ctx.target_strip else {
        return;
    };
    let [src_logical_w, src_logical_h] = ctx.viewport.src_logical_size;
    let strip_rect = overview_target_strip_rect(OverviewStripPlacement {
        viewport_w: src_logical_w,
        viewport_h: src_logical_h,
        avail_top: ctx.avail_top,
        strip_w: strip_w.max(1) as f32,
        strip_h: strip_h.max(1) as f32,
    });
    push_overview_deco_quad(items, ctx, ctx.target_strip, (strip_rect, 1.0, None));
}

/// Emits Layer 3e-3 visual bell pulse flash and Layer 3f top-layer overview HUD pills.
pub(super) fn emit_bell_and_overview_huds(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &OverviewEmitCtx<'_>,
) {
    emit_visual_bell_flash(items, ctx);

    if !ctx.overview_active || ctx.isolating_window {
        return;
    }
    if ctx.has_filter_bar {
        emit_overview_filter_bar_hud(items, ctx);
        emit_overview_empty_state_hud(items, ctx);
    }
    emit_overview_target_strip_hud(items, ctx);
}

/// Emits Layer 8.5 IME candidate popups above Overlay panels.
pub(super) fn emit_ime_popups_layer(
    items: &mut Vec<SceneItem<'_>>,
    state_and_vp: (&KylverState, &OutputSceneViewport),
    hdr_ctx: &OutputHdrFrameState,
    synced_and_isolated: (&SyncedSurfaceBuffers, bool),
) {
    let (state, viewport) = state_and_vp;
    let (synced, isolating_window) = synced_and_isolated;
    if state.core.is_locked() || isolating_window {
        return;
    }
    let ime_popups = if viewport.multi_output {
        state
            .ime
            .visible_popups_for_output(viewport.scene_output_id)
    } else {
        state.ime.visible_popups()
    };
    for popup in ime_popups {
        let parent_win = resolve_ime_parent_window_id(state, &popup.surface);
        push_surface_tree_items_with_hdr(
            items,
            popup.surface.wl_surface(),
            ((popup.origin.x, popup.origin.y), 1.0),
            synced,
            (hdr_ctx, state, parent_win),
        );
    }
}

/// Borrowed pointer, DnD, and cursor parameters for Layer 9 and Layer 10 emission.
pub(super) struct CursorAndDndEmitCtx<'a> {
    pub(super) state: &'a KylverState,
    pub(super) synced: &'a SyncedSurfaceBuffers,
    pub(super) viewport: &'a OutputSceneViewport,
    pub(super) hdr_ctx: &'a OutputHdrFrameState,
    pub(super) software_cursor_metrics: Option<(u32, u32, i32, i32)>,
    pub(super) ssd_hover_cursor: SsdCursorIcon,
    pub(super) broker_badge: bool,
    pub(super) overview_active: bool,
    pub(super) isolating_window: bool,
}

fn try_emit_client_cursor(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &CursorAndDndEmitCtx<'_>,
    local_pointer: Point<f64, Logical>,
    force_default: bool,
) -> bool {
    if force_default || ctx.ssd_hover_cursor != SsdCursorIcon::Default {
        return false;
    }
    let CursorImageStatus::Surface(ref cursor_surface) = ctx.state.cursor_status else {
        return false;
    };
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
    let before = items.len();
    push_surface_tree_items_with_hdr(
        items,
        cursor_surface,
        (origin, 1.0),
        ctx.synced,
        (ctx.hdr_ctx, ctx.state, None),
    );
    items.len() > before
}

fn emit_dnd_icon_item(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &CursorAndDndEmitCtx<'_>,
    local_pointer: Point<f64, Logical>,
) {
    if ctx.isolating_window {
        return;
    }
    let Some(ref dnd_icon) = ctx.state.dnd_icon else {
        return;
    };
    if !dnd_icon.surface.alive() {
        return;
    }
    let origin = (
        local_pointer.x.round() as i32 + dnd_icon.offset.x,
        local_pointer.y.round() as i32 + dnd_icon.offset.y,
    );
    push_surface_tree_items_with_hdr(
        items,
        &dnd_icon.surface,
        (origin, 1.0),
        ctx.synced,
        (ctx.hdr_ctx, ctx.state, None),
    );
}

fn is_cursor_hidden_on_frame(ctx: &CursorAndDndEmitCtx<'_>, force_default: bool) -> bool {
    if force_default {
        return false;
    }
    ctx.state.is_pointer_locked() || matches!(ctx.state.cursor_status, CursorImageStatus::Hidden)
}

fn emit_pointer_cursor(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &CursorAndDndEmitCtx<'_>,
    local_pointer: Point<f64, Logical>,
) {
    let Some((cw, ch, hx, hy)) = ctx.software_cursor_metrics else {
        return;
    };
    let force_default = ctx.broker_badge
        || ctx.state.shell.has_visible_overlay_or_launcher()
        || ctx.overview_active;
    if is_cursor_hidden_on_frame(ctx, force_default) {
        return;
    }
    if !try_emit_client_cursor(items, ctx, local_pointer, force_default) {
        push_software_cursor_item(items, local_pointer, (cw, ch), (hx, hy));
    }
}

/// Emits Layer 9 DnD preview icon and Layer 10 pointer cursor.
pub(super) fn emit_dnd_and_cursor_layers(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &CursorAndDndEmitCtx<'_>,
) {
    let local_pointer = ctx.viewport.local_pointer(ctx.state.pointer_location);
    let on_output = ctx.viewport.pointer_on_output(local_pointer);
    if on_output {
        emit_dnd_icon_item(items, ctx, local_pointer);
    }
    if ctx.broker_badge {
        super::broker_badge::emit(
            items,
            ctx.state,
            ctx.viewport.scene_output_id,
            ctx.viewport.src_logical_size,
        );
    }
    if on_output {
        emit_pointer_cursor(items, ctx, local_pointer);
    }
}
