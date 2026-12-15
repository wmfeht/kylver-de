//! Anchored Luau popup panel surface ([`LuauPanelSurface`]) and non-interactive HUD / OSD
//! overlay surface ([`LuauHudSurface`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_kit::panel_ui::{PanelStyle, panel_card_frame_with_effects};
use kylver_luau::{ExtensionKind, ExtensionManager, ExtensionStatus, OverlayCtx, PanelCtx};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    BarAnchorRegistry, ComponentHost, KeyboardMode, LUAU_HUD_SURFACE_ID, LUAU_PANEL_SURFACE_ID,
    LogicalRect, PanelRole, PopoutKind, PopupCardSpec, PopupCoordinator, ShellAction,
    ShellComponent, ShellDispatcher, SurfaceContext, SurfaceLayer, SurfacePlacement, SurfaceSpec,
    fallback_anchor_for_section,
};
use rune::{Cx, El, Key, KeyEvent, Tx, el};

use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, RenderViewCtx, ScaledImagePool, TooltipAnchorCache,
    default_image_cache, key_event_to_json, render_view_node,
};

/// Slices subscribed to by [`LuauPanelSurface`] and [`LuauHudSurface`].
pub const LUAU_OVERLAY_SLICES: &[ServiceSlice] = &ServiceSlice::ALL;

/// Anchored popup panel overlay surface (`panel_id = "luau-panel"`) backed by
/// [`ExtensionManager::render_panel`] and [`PopupCoordinator`].
pub struct LuauPanelSurface {
    extensions: Arc<Mutex<ExtensionManager>>,
    popups: Arc<Mutex<PopupCoordinator>>,
    bar_anchors: Arc<BarAnchorRegistry>,
    tooltip_anchors: Arc<TooltipAnchorCache>,
    image_pool: Arc<ScaledImagePool>,
    dispatcher: ShellDispatcher,
    has_rendered_popup: AtomicBool,
}

impl std::fmt::Debug for LuauPanelSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LuauPanelSurface").finish_non_exhaustive()
    }
}

impl LuauPanelSurface {
    /// Creates a new [`LuauPanelSurface`] wired to shared extension, popup, and anchor state.
    #[must_use]
    pub fn new(
        extensions: Arc<Mutex<ExtensionManager>>,
        popups: Arc<Mutex<PopupCoordinator>>,
        bar_anchors: Arc<BarAnchorRegistry>,
        dispatcher: ShellDispatcher,
    ) -> Self {
        Self {
            extensions,
            popups,
            bar_anchors,
            tooltip_anchors: Arc::new(TooltipAnchorCache::default()),
            image_pool: default_image_cache(),
            dispatcher,
            has_rendered_popup: AtomicBool::new(false),
        }
    }

    fn active_owner_and_rect(
        &self,
        ctx: &SurfaceContext,
    ) -> Option<(String, Option<String>, LogicalRect)> {
        let popups = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = popups.active()?;
        let owner = active.kind.owner_id().to_owned();
        let content_panel_id = active.content_panel_id.clone();
        let mut rect = active.kind.card_rect();
        if !rect.width.is_finite() || rect.width < 120.0 {
            let raw_output = ctx.output_size();
            let output_size = (
                if raw_output.0.is_finite() && raw_output.0 > 0.0 {
                    raw_output.0
                } else {
                    kylver_shell_core::DEFAULT_OUTPUT_WIDTH
                },
                if raw_output.1.is_finite() && raw_output.1 > 0.0 {
                    raw_output.1
                } else {
                    kylver_shell_core::DEFAULT_OUTPUT_HEIGHT
                },
            );
            let bar_cfg = &ctx.snapshot.config.bar;
            let bar_edge = bar_cfg.position;
            let bar_h = effective_bar_clearance(ctx);
            let anchor = self
                .bar_anchors
                .any_for_owner(&owner)
                .map(|a| a.rect)
                .unwrap_or_else(|| {
                    fallback_anchor_for_section(
                        kylver_shell_core::BarSection::Right,
                        bar_edge,
                        bar_h,
                        None,
                        8.0,
                        output_size,
                    )
                });
            let default_y = match bar_edge {
                kylver_shell_core::BarEdge::Bottom => {
                    (output_size.1 - bar_h - 8.0 - 420.0).max(8.0)
                }
                _ => bar_h + 8.0,
            };
            rect = LogicalRect {
                x: (anchor.x + anchor.width - 360.0).clamp(8.0, (output_size.0 - 368.0).max(8.0)),
                y: default_y,
                width: 360.0,
                height: 420.0,
            };
        }
        Some((owner, content_panel_id, rect))
    }
}

fn effective_bar_clearance(ctx: &SurfaceContext) -> f32 {
    let bar_cfg = &ctx.snapshot.config.bar;
    let base = (ctx.snapshot.theme.tokens.space.bar_height * bar_cfg.bar_height_scale).max(24.0);
    let floating_gap_y = if bar_cfg.floating && bar_cfg.floating_margin_y.is_finite() {
        bar_cfg.floating_margin_y.max(0.0)
    } else {
        0.0
    };
    base + floating_gap_y
}

/// Computes sanitized `(card_y, available_outer_height, inner_max_height)` for a popup panel so
/// tall panels never overflow `raw_output_height` or overlap a bottom-positioned bar, even on
/// tiny viewports or when `raw_output_height` is non-finite.
fn compute_panel_vertical_bounds(
    raw_card_y: f32,
    raw_output_height: f32,
    bar_edge: kylver_shell_core::BarEdge,
    bar_thickness: f32,
) -> (f32, f32, f32) {
    let safe_output_h = if raw_output_height.is_finite() && raw_output_height > 0.0 {
        raw_output_height
    } else {
        kylver_shell_core::DEFAULT_OUTPUT_HEIGHT
    };
    let safe_bar_thickness = if bar_thickness.is_finite() {
        bar_thickness.max(0.0)
    } else {
        30.0
    };
    let top_margin = 8.0_f32;
    let bottom_margin = match bar_edge {
        kylver_shell_core::BarEdge::Bottom => safe_bar_thickness + 8.0,
        _ => 8.0,
    };
    let max_bottom = (safe_output_h - bottom_margin).max(top_margin);
    let max_usable_height = (max_bottom - top_margin).max(0.0);
    let min_outer_height = 60.0_f32.min(max_usable_height);
    let max_card_y = (max_bottom - min_outer_height).max(top_margin);
    let initial_y = if raw_card_y.is_finite() {
        raw_card_y.max(0.0)
    } else {
        38.0
    };
    let card_y = initial_y.clamp(top_margin, max_card_y);
    let available_outer_height = (max_bottom - card_y).max(min_outer_height);
    let inner_max_height =
        (available_outer_height - 30.0).max(30.0_f32.min(available_outer_height));
    (card_y, available_outer_height, inner_max_height)
}

struct PanelLayout {
    output_size: (f32, f32),
    outer_width: f32,
    card_x: f32,
    card_y: f32,
    available_outer_height: f32,
    inner_content_width: f32,
    inner_max_height: f32,
}

impl PanelLayout {
    fn new(ctx: &SurfaceContext, card_rect: LogicalRect) -> Self {
        let raw_output_size = ctx.output_size();
        let safe_output_w = if raw_output_size.0.is_finite() && raw_output_size.0 > 0.0 {
            raw_output_size.0
        } else {
            kylver_shell_core::DEFAULT_OUTPUT_WIDTH
        };
        let safe_output_h = if raw_output_size.1.is_finite() && raw_output_size.1 > 0.0 {
            raw_output_size.1
        } else {
            kylver_shell_core::DEFAULT_OUTPUT_HEIGHT
        };
        let output_size = (safe_output_w, safe_output_h);
        let outer_width = if card_rect.width.is_finite() {
            card_rect.width.clamp(220.0, 2400.0)
        } else {
            360.0
        };
        let card_x = if card_rect.x.is_finite() {
            card_rect.x.max(0.0)
        } else {
            8.0
        };
        // `panel_card_frame_with_effects` applies 14px padding + 1px border on each side (30px
        // total); compute sanitized vertical bounds accounting for `BarEdge::Bottom` clearance
        // and tiny/non-finite viewports so Luau panel rows never clip or overflow the viewport.
        let inner_content_width = (outer_width - 30.0).max(190.0);
        let bar_clearance = effective_bar_clearance(ctx);
        let (card_y, available_outer_height, inner_max_height) = compute_panel_vertical_bounds(
            card_rect.y,
            raw_output_size.1,
            ctx.snapshot.config.bar.position,
            bar_clearance,
        );
        Self {
            output_size,
            outer_width,
            card_x,
            card_y,
            available_outer_height,
            inner_content_width,
            inner_max_height,
        }
    }
}

impl LuauPanelSurface {
    fn cycle_panel(&self, forward: bool) -> bool {
        let mut popups = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = popups.cycle_same_section_panel(forward).cloned();
        if let Some(target) = &next {
            let spec = PopupCardSpec {
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                owner_id: target.owner_id.clone(),
                section: target.section,
                anchor_rect: target.rect,
                size: (360.0, 420.0),
                max_height: None,
                bar_edge: kylver_shell_core::BarEdge::Top,
                bar_thickness: 30.0,
                gaps_out: 8.0,
                monitor_size: (
                    kylver_shell_core::DEFAULT_OUTPUT_WIDTH,
                    kylver_shell_core::DEFAULT_OUTPUT_HEIGHT,
                ),
                monitor_global_id: target.monitor_global_id,
                outside_click_dismiss: true,
            };
            let _ = popups.request_popout(PopoutKind::Card(spec), false, Instant::now());
        }
        next.is_some()
    }

    fn empty_panel(&self, ctx: &SurfaceContext) -> El {
        self.has_rendered_popup.store(false, Ordering::Release);
        if ctx.visible {
            self.dispatcher.dispatch(ShellAction::DismissPopout);
        }
        el().key("luau-panel-empty")
            .w_full()
            .h_full()
            .on_press(|host: &mut ComponentHost| {
                host.dispatch(ShellAction::DismissPopout);
            })
    }

    fn panel_node(&self, owner_id: &str, panel_ctx: &PanelCtx) -> Option<kylver_luau::ViewNode> {
        let mut mgr = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mgr.render_panel(owner_id, panel_ctx)
        })) {
            Ok(node) => node,
            Err(_) => {
                tracing::error!(
                    extension = %owner_id,
                    "isolated panic inside Luau extension render_panel"
                );
                None
            }
        }
    }
}

impl ShellComponent for LuauPanelSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            role: PanelRole::Panel,
            layer: SurfaceLayer::Top,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::OnDemand,
            initially_visible: false,
            glass_blur_px: 16,
            glass_opacity_u8: 238,
        }
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        LUAU_OVERLAY_SLICES
    }

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        crate::panel_glass_spec_from_look(&look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(&look, None))
    }

    fn on_show(&mut self) {
        self.has_rendered_popup.store(false, Ordering::Release);
    }

    fn on_hide(&mut self) {
        self.has_rendered_popup.store(false, Ordering::Release);
        self.image_pool.clear();
        self.tooltip_anchors.clear();
    }

    fn on_key(
        &mut self,
        _ctx: &SurfaceContext,
        key: &KeyEvent,
        _tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        if key.key == Key::Escape {
            dispatcher.dispatch(ShellAction::DismissPopout);
            return true;
        }
        if key.key == Key::Tab && self.cycle_panel(!key.mods.shift) {
            dispatcher.dispatch(ShellAction::RequestRedraw);
            return true;
        }

        let owner = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned);
        if let Some(ext_id) = owner {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mgr.dispatch_action(&ext_id, "key", key_event_to_json(key))
            })) {
                Ok(Ok(())) => {
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                    return true;
                }
                Ok(Err(_)) => {}
                Err(_) => {
                    tracing::error!(
                        extension = %ext_id,
                        "isolated panic inside Luau panel key handler"
                    );
                }
            }
        }
        false
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let Some((owner_id, content_panel_id, card_rect)) = self.active_owner_and_rect(ctx) else {
            return self.empty_panel(ctx);
        };

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let panel_style = PanelStyle::from_look(&look);
        let layout = PanelLayout::new(ctx, card_rect);
        let panel_ctx = PanelCtx {
            monitor_name: ctx.output_name().unwrap_or("primary").to_owned(),
            panel_id: Some(content_panel_id.unwrap_or_else(|| owner_id.clone())),
            width: layout.inner_content_width,
            max_height: layout.inner_max_height,
            font_scale: panel_style.font_scale,
            reduce_motion: !look.animations,
        };

        let Some(view_node) = self.panel_node(&owner_id, &panel_ctx) else {
            return self.empty_panel(ctx);
        };
        self.has_rendered_popup.store(true, Ordering::Release);

        let action_sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(
            Arc::clone(&self.extensions),
            self.dispatcher.clone(),
        ));
        let monitor_name = ctx.output_name().map(str::to_owned);
        let monitor_gid = ctx.output.as_ref().map(|o| o.global_name);
        let render_ctx = RenderViewCtx::panel(&look, owner_id.clone(), action_sink)
            .with_image_pool(Arc::clone(&self.image_pool))
            .with_panel_style(panel_style)
            .with_monitor(monitor_name, monitor_gid)
            .with_panel_surface(true, (0.0, 0.0), layout.output_size)
            .with_tooltip_anchors(Arc::clone(&self.tooltip_anchors));

        let body = render_view_node(&view_node, &render_ctx);
        let card = panel_card_frame_with_effects(
            &format!("luau-panel-card:{owner_id}"),
            &owner_id,
            layout.outer_width,
            panel_style.corner_radius,
            1.0,
            &look,
            Some(&look.effects),
            [body],
        )
        .max_h(layout.available_outer_height)
        .on_background_press(|_host: &mut ComponentHost| {});

        let backdrop = el().key("luau-panel-backdrop").w_full().h_full().on_press(
            |host: &mut ComponentHost| {
                host.dispatch(ShellAction::DismissPopout);
            },
        );

        el().key("luau-panel-root")
            .w_full()
            .h_full()
            .child(backdrop)
            .child(
                el().key(format!("luau-panel-pos:{owner_id}"))
                    .absolute(layout.card_x, layout.card_y)
                    .child(card),
            )
    }

    fn has_custom_input_region(&self) -> bool {
        true
    }

    fn input_region(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        if !ctx.visible || !self.has_rendered_popup.load(Ordering::Acquire) {
            return Some(Vec::new());
        }
        let has_active_popout = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active()
            .is_some();
        if !has_active_popout {
            return Some(Vec::new());
        }
        let has_rendered_backdrop = elements
            .iter()
            .any(|el| el.key.as_deref() == Some("luau-panel-backdrop"));
        if has_rendered_backdrop {
            // Full-surface input region so clicks on the popup card work and clicks outside hit
            // `luau-panel-backdrop` to dismiss the popup.
            None
        } else {
            // Empty click-through input region whenever no interactive popup + backdrop is mounted.
            Some(Vec::new())
        }
    }
}

impl Drop for LuauPanelSurface {
    fn drop(&mut self) {
        self.image_pool.clear();
    }
}

/// Non-interactive HUD / OSD overlay surface (`panel_id = "luau-hud"`) hosting all active
/// [`ExtensionKind::Hud`] Luau extensions with [`KeyboardMode::None`].
pub struct LuauHudSurface {
    extensions: Arc<Mutex<ExtensionManager>>,
    image_pool: Arc<ScaledImagePool>,
    dispatcher: ShellDispatcher,
}

impl std::fmt::Debug for LuauHudSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LuauHudSurface").finish_non_exhaustive()
    }
}

impl LuauHudSurface {
    /// Creates a new [`LuauHudSurface`] wired to `extensions` and `dispatcher`.
    #[must_use]
    pub fn new(extensions: Arc<Mutex<ExtensionManager>>, dispatcher: ShellDispatcher) -> Self {
        Self {
            extensions,
            image_pool: default_image_cache(),
            dispatcher,
        }
    }
}

impl ShellComponent for LuauHudSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            panel_id: LUAU_HUD_SURFACE_ID.to_owned(),
            role: PanelRole::Hud,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::None,
            initially_visible: false,
            glass_blur_px: 0,
            glass_opacity_u8: u8::MAX,
        }
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        LUAU_OVERLAY_SLICES
    }

    // Intentionally inherits the default `PanelGlassSpec { blur_px: 0, opacity_u8: 255 }` from
    // `spec()`: `LuauHudSurface` is a click-through fullscreen container hosting small floating
    // OSD pills (which inherit per-element transparency via `resolve_color("popup.bg", &look)`),
    // so full-surface blur/tint would blur the whole display and block KMS overlay promotion.

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(&look, None))
    }

    fn on_hide(&mut self) {
        self.image_pool.clear();
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let output_size = ctx.output_size();
        let overlay_ctx = OverlayCtx {
            monitor_name: ctx.output_name().unwrap_or("primary").to_owned(),
            width: output_size.0.round().max(1.0) as u32,
            height: output_size.1.round().max(1.0) as u32,
            scale: ctx.scale as f64,
            font_scale: look.font_scale(),
            reduce_motion: !look.animations,
        };

        let hud_ids: Vec<String> = {
            let mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.list_extensions()
                .into_iter()
                .filter(|ext| {
                    ext.status == ExtensionStatus::Active
                        && ext.manifest.has_kind(ExtensionKind::Hud)
                })
                .map(|ext| ext.id)
                .collect()
        };

        let action_sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(
            Arc::clone(&self.extensions),
            self.dispatcher.clone(),
        ));
        let mut root = el().key("luau-hud-root").w_full().h_full();

        for ext_id in hud_ids {
            let maybe_node = {
                let mut mgr = self
                    .extensions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    mgr.render_hud(&ext_id, &overlay_ctx)
                })) {
                    Ok(node) => node,
                    Err(_) => {
                        tracing::error!(
                            extension = %ext_id,
                            "isolated panic inside Luau extension render_hud"
                        );
                        None
                    }
                }
            };
            if let Some(view_node) = maybe_node {
                let render_ctx = RenderViewCtx::panel(&look, ext_id, Arc::clone(&action_sink))
                    .with_image_pool(Arc::clone(&self.image_pool));
                root = root.child(render_view_node(&view_node, &render_ctx));
            }
        }
        root
    }
}

impl Drop for LuauHudSurface {
    fn drop(&mut self) {
        self.image_pool.clear();
    }
}

#[cfg(test)]
mod appearance_tests;
#[cfg(test)]
mod geometry_tests;
#[cfg(test)]
mod tests;
