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
        if key.key == Key::Tab {
            let forward = !key.mods.shift;
            let next_target = {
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
                next
            };
            if next_target.is_some() {
                dispatcher.dispatch(ShellAction::RequestRedraw);
                return true;
            }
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
            self.has_rendered_popup.store(false, Ordering::Release);
            if ctx.visible {
                self.dispatcher.dispatch(ShellAction::DismissPopout);
            }
            return el().key("luau-panel-empty").w_full().h_full().on_press(
                |host: &mut ComponentHost| {
                    host.dispatch(ShellAction::DismissPopout);
                },
            );
        };

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let panel_style = PanelStyle::from_look(&look);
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
        let panel_ctx = PanelCtx {
            monitor_name: ctx.output_name().unwrap_or("primary").to_owned(),
            panel_id: Some(content_panel_id.unwrap_or_else(|| owner_id.clone())),
            width: inner_content_width,
            max_height: inner_max_height,
            font_scale: panel_style.font_scale,
            reduce_motion: !look.animations,
        };

        let maybe_node = {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mgr.render_panel(&owner_id, &panel_ctx)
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
        };

        let Some(view_node) = maybe_node else {
            self.has_rendered_popup.store(false, Ordering::Release);
            if ctx.visible {
                self.dispatcher.dispatch(ShellAction::DismissPopout);
            }
            return el().key("luau-panel-empty").w_full().h_full().on_press(
                |host: &mut ComponentHost| {
                    host.dispatch(ShellAction::DismissPopout);
                },
            );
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
            .with_panel_surface(true, (0.0, 0.0), output_size)
            .with_tooltip_anchors(Arc::clone(&self.tooltip_anchors));

        let body = render_view_node(&view_node, &render_ctx);
        let card = panel_card_frame_with_effects(
            &format!("luau-panel-card:{owner_id}"),
            &owner_id,
            outer_width,
            panel_style.corner_radius,
            1.0,
            &look,
            Some(&look.effects),
            [body],
        )
        .max_h(available_outer_height)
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
                    .absolute(card_x, card_y)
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
mod tests {
    use std::sync::mpsc;

    use kylver_luau::NoopHostBridge;
    use kylver_services::ServiceHub;
    use kylver_shell_core::{ComponentPanelDriver, PanelDriver};
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn luau_panel_surface_renders_active_panel_and_dismisses_on_escape() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("quick-audio");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.audio"
name = "Audio"
version = "0.1.0"
kinds = ["panel"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_panel(_state, _ctx)
    return ui.col({ ui.panel_hero({ title = "Audio Panel" }), ui.text("Master 80%") })
end
return ext
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let mgr = Arc::new(Mutex::new(mgr));
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        {
            let mut p = popups.lock().expect("popups lock");
            let _ = p.request_anchored_card(
                "test.audio",
                LogicalRect::from_array([1000.0, 0.0, 40.0, 30.0]),
                (340.0, 320.0),
                (1440.0, 900.0),
                None,
                Instant::now(),
            );
        }

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            snap,
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let surface = LuauPanelSurface::new(mgr, popups, anchors, dispatcher.clone());
        let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
            .expect("create panel driver");

        let meta = driver
            .step_frame(0.0, &dispatcher)
            .expect("step panel")
            .expect("commit");
        assert!(meta.instance_count > 0);

        driver.on_keyboard_enter();
        assert!(driver.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher));
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step after escape");
        assert_eq!(
            rx.try_recv().expect("dismiss action"),
            ShellAction::DismissPopout
        );
    }

    #[test]
    fn luau_panel_interior_click_does_not_dismiss_while_backdrop_click_does() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("quick-audio");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.audio"
name = "Audio"
version = "0.1.0"
kinds = ["panel"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_panel(_state, _ctx)
    return ui.col({ ui.panel_hero({ title = "Audio Panel" }), ui.text("Static body") })
end
return ext
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let mgr = Arc::new(Mutex::new(mgr));
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        let card_rect = {
            let mut p = popups.lock().expect("popups lock");
            let _ = p.request_anchored_card(
                "test.audio",
                LogicalRect::from_array([1000.0, 0.0, 40.0, 30.0]),
                (340.0, 320.0),
                (1440.0, 900.0),
                None,
                Instant::now(),
            );
            p.active().expect("active popout").kind.card_rect()
        };

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            snap,
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let surface = LuauPanelSurface::new(mgr, popups, anchors, dispatcher.clone());
        let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
            .expect("create panel driver");
        let _ = driver
            .step_frame(0.0, &dispatcher)
            .expect("initial panel frame");

        // Click inside the panel card on non-button text -> must be absorbed, no dismiss.
        let inside_x = card_rect.x + 24.0;
        let inside_y = card_rect.y + 24.0;
        driver.on_pointer_move(inside_x, inside_y);
        driver.on_pointer_button(inside_x, inside_y, rune::PointerButton::Primary, true);
        driver.on_pointer_button(inside_x, inside_y, rune::PointerButton::Primary, false);
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step after interior click");
        assert!(
            rx.try_recv().is_err(),
            "clicking inside Luau panel card must not dismiss popout"
        );

        // Click outside on the backdrop -> must dismiss popout.
        driver.on_pointer_move(20.0, 20.0);
        driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, true);
        driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, false);
        let _ = driver
            .step_frame(2.0 / 60.0, &dispatcher)
            .expect("step after backdrop click");
        assert_eq!(
            rx.try_recv().expect("dismiss action from backdrop"),
            ShellAction::DismissPopout
        );
    }

    #[test]
    fn luau_hud_surface_renders_active_hud_extension_in_cpu_runtime() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("volume-osd");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.osd"
name = "OSD"
version = "0.1.0"
kinds = ["hud"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_hud(_state, _ctx)
    return ui.row({ ui.text("Volume 75%"), ui.progress(0.75) })
end
return ext
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let surface = LuauHudSurface::new(Arc::new(Mutex::new(mgr)), ShellDispatcher::noop());
        assert_eq!(surface.spec().keyboard_mode, KeyboardMode::None);
        assert_eq!(surface.spec().role, PanelRole::Hud);

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(LUAU_HUD_SURFACE_ID, snap, None, (1440.0, 900.0), 1.0, true);
        let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, ShellDispatcher::noop())
            .expect("create hud driver");
        let meta = driver
            .step_frame(0.0, &ShellDispatcher::noop())
            .expect("step hud")
            .expect("commit");
        assert!(meta.instance_count > 0);
    }

    fn render_tall_panel_card_rect(
        viewport: (f32, f32),
        ctx_logical_size: (f32, f32),
        bar_edge: kylver_shell_core::BarEdge,
        card_anchor: LogicalRect,
    ) -> [f32; 4] {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("tall-panel");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.tall"
name = "Tall Panel"
version = "0.1.0"
kinds = ["panel"]
"#,
        )
        .expect("manifest");
        // Render 40 rows (~1000px natural height) to exercise strict height clamping.
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_panel(_state, _ctx)
    local rows = {}
    for i = 1, 40 do
        table.insert(rows, ui.row({ height = 24 }, { ui.text("Row " .. tostring(i)) }))
    end
    return ui.col({ gap = 4 }, rows)
end
return ext
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let mgr = Arc::new(Mutex::new(mgr));
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let dispatcher = ShellDispatcher::noop();

        {
            let mut p = popups.lock().expect("popups lock");
            let spec = PopupCardSpec {
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                owner_id: "test.tall".to_owned(),
                section: kylver_shell_core::BarSection::Right,
                anchor_rect: card_anchor,
                size: (360.0, 420.0),
                max_height: None,
                bar_edge,
                bar_thickness: 30.0,
                gaps_out: 8.0,
                monitor_size: viewport,
                monitor_global_id: None,
                outside_click_dismiss: true,
            };
            let _ = p.request_popout(PopoutKind::Card(spec), false, Instant::now());
        }

        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.config.bar.position = bar_edge;
        let ctx = SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            Arc::new(snap),
            None,
            ctx_logical_size,
            1.0,
            true,
        );
        let surface = LuauPanelSurface::new(mgr, popups, anchors, dispatcher.clone());
        let host = ComponentHost::new(Box::new(surface), ctx, dispatcher);
        let mut rt = rune::Runtime::new(
            host,
            |host: &ComponentHost, cx: &mut Cx<ComponentHost>| host.component.view(&host.ctx, cx),
            viewport,
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some("luau-panel-card:test.tall"))
            .expect("luau-panel-card:test.tall must be laid out")
            .rect
    }

    #[test]
    fn bottom_bar_tall_panel_never_overlaps_bottom_bar() {
        let viewport = (1440.0_f32, 900.0_f32);
        let bar_h = 30.0_f32;
        let (card_y, avail_h, inner_h) = compute_panel_vertical_bounds(
            442.0,
            viewport.1,
            kylver_shell_core::BarEdge::Bottom,
            bar_h,
        );
        assert!(card_y >= 8.0);
        assert!(
            card_y + avail_h <= viewport.1 - bar_h - 8.0 + 0.01,
            "bottom-bar panel must reserve bar_thickness + 8px: card_y={card_y}, avail_h={avail_h}"
        );
        assert_eq!(inner_h, (avail_h - 30.0).max(30.0));

        // End-to-end Rune layout check with a 1000px-tall Luau panel above a bottom bar.
        let card_rect = render_tall_panel_card_rect(
            viewport,
            viewport,
            kylver_shell_core::BarEdge::Bottom,
            LogicalRect::from_array([1200.0, viewport.1 - bar_h, 40.0, bar_h]),
        );
        assert!(
            card_rect[1] >= 0.0 && card_rect[1] + card_rect[3] <= viewport.1 - bar_h - 7.5,
            "rendered tall bottom-bar panel overlapped bottom bar: {card_rect:?}"
        );
    }

    #[test]
    fn tiny_viewport_and_low_card_y_shift_upward_without_overflow() {
        // Low card_y on a tiny 200px viewport must shift upward and never overflow output_h.
        let (card_y, avail_h, inner_h) =
            compute_panel_vertical_bounds(180.0, 200.0, kylver_shell_core::BarEdge::Top, 30.0);
        assert!((8.0..180.0).contains(&card_y));
        assert!(
            card_y + avail_h <= 200.0 - 8.0 + 0.01,
            "tiny viewport panel overflowed: card_y={card_y}, avail_h={avail_h}"
        );
        assert_eq!(inner_h, (avail_h - 30.0).max(30.0));

        // Near-bottom anchor on BarEdge::Bottom must also shift upward and clear bottom bar.
        let (b_y, b_h, _) =
            compute_panel_vertical_bounds(850.0, 900.0, kylver_shell_core::BarEdge::Bottom, 30.0);
        assert!((8.0..850.0).contains(&b_y));
        assert!(b_y + b_h <= 900.0 - 38.0 + 0.01);

        // End-to-end Rune layout check on a tiny 200px viewport.
        let card_rect = render_tall_panel_card_rect(
            (800.0, 200.0),
            (800.0, 200.0),
            kylver_shell_core::BarEdge::Top,
            LogicalRect::from_array([600.0, 170.0, 40.0, 30.0]),
        );
        assert!(
            card_rect[1] >= 0.0 && card_rect[1] + card_rect[3] <= 200.0 - 7.5,
            "tiny viewport rendered panel overflowed: {card_rect:?}"
        );
    }

    #[test]
    fn non_finite_output_height_falls_back_safely() {
        for bad_h in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 0.0, -100.0] {
            let (card_y, avail_h, inner_h) =
                compute_panel_vertical_bounds(38.0, bad_h, kylver_shell_core::BarEdge::Top, 30.0);
            assert!(card_y.is_finite() && avail_h.is_finite() && inner_h.is_finite());
            assert!(
                card_y + avail_h <= kylver_shell_core::DEFAULT_OUTPUT_HEIGHT - 8.0 + 0.01,
                "non-finite output height {bad_h} produced invalid bounds: card_y={card_y}, avail_h={avail_h}"
            );
            assert!(inner_h >= 30.0);
        }

        // End-to-end LuauPanelSurface render with non-finite SurfaceContext logical height.
        let card_rect = render_tall_panel_card_rect(
            (1440.0, 900.0),
            (1440.0, f32::NAN),
            kylver_shell_core::BarEdge::Top,
            LogicalRect::from_array([1000.0, 0.0, 40.0, 30.0]),
        );
        assert!(
            card_rect.iter().all(|v| v.is_finite()),
            "panel card rect must remain finite when SurfaceContext height is NaN: {card_rect:?}"
        );
        assert!(
            card_rect[1] + card_rect[3] <= kylver_shell_core::DEFAULT_OUTPUT_HEIGHT - 7.5,
            "fallback height must clamp card within DEFAULT_OUTPUT_HEIGHT: {card_rect:?}"
        );
    }

    #[test]
    fn luau_panel_empty_or_unrenderable_popup_is_click_through_and_self_dismisses() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("nil-panel");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.nil"
name = "Nil"
version = "0.1.0"
kinds = ["panel"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_panel(_state, _ctx)
    return nil
end
return ext
"#,
        )
        .expect("script");

        let ok_dir = tmp.path().join("ok-panel");
        std::fs::create_dir_all(&ok_dir).expect("mkdir");
        std::fs::write(
            ok_dir.join("manifest.toml"),
            r#"
id = "test.ok"
name = "OK"
version = "0.1.0"
kinds = ["panel"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ok_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_panel(_state, _ctx)
    return ui.col({ ui.text("Visible card") })
end
return ext
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let mgr = Arc::new(Mutex::new(mgr));
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let hidden_ctx = SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (1440.0, 900.0),
            1.0,
            false,
        );
        let surface = LuauPanelSurface::new(
            Arc::clone(&mgr),
            Arc::clone(&popups),
            Arc::clone(&anchors),
            dispatcher.clone(),
        );
        let mut driver =
            ComponentPanelDriver::new(Box::new(surface), hidden_ctx, dispatcher.clone())
                .expect("create panel driver");

        // 1. Initially hidden -> empty click-through input region.
        assert_eq!(driver.input_region(), Some(Vec::new()));

        // 2. Visible with NO active popout in PopupCoordinator -> empty click-through + self-dismiss.
        let visible_ctx = SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        driver.set_visible(true);
        driver.on_context(&visible_ctx);
        assert_eq!(driver.input_region(), Some(Vec::new()));
        let _ = driver.step_frame(0.0, &dispatcher).expect("step empty");
        assert_eq!(
            driver.input_region(),
            Some(Vec::new()),
            "empty luau-panel must remain click-through"
        );
        assert_eq!(
            rx.try_recv().expect("self-dismiss action"),
            ShellAction::DismissPopout
        );

        // 3. Valid popup -> full-surface input region (`None`) after frame commit so backdrop clicks work.
        {
            let mut p = popups.lock().expect("popups");
            let _ = p.request_anchored_card(
                "test.ok",
                LogicalRect::from_array([1200.0, 0.0, 48.0, 30.0]),
                (340.0, 320.0),
                (1440.0, 900.0),
                None,
                Instant::now(),
            );
        }
        driver.on_context(&visible_ctx);
        let _ = driver.step_frame(1.0 / 60.0, &dispatcher).expect("step ok");
        assert_eq!(
            driver.input_region(),
            None,
            "active rendered popup with backdrop must use full-surface input region"
        );

        // 4. Hide and re-show with an extension whose render_panel returns `nil`:
        //    stale elements from `test.ok` must NOT leak a blocking input region even BEFORE step_frame!
        driver.set_visible(false);
        let hidden_ctx = SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (1440.0, 900.0),
            1.0,
            false,
        );
        driver.on_context(&hidden_ctx);
        assert_eq!(driver.input_region(), Some(Vec::new()));

        {
            let mut p = popups.lock().expect("popups");
            let _ = p.request_anchored_card(
                "test.nil",
                LogicalRect::from_array([1200.0, 0.0, 48.0, 30.0]),
                (340.0, 320.0),
                (1440.0, 900.0),
                None,
                Instant::now(),
            );
        }
        driver.set_visible(true);
        driver.on_context(&visible_ctx);
        assert_eq!(
            driver.input_region(),
            Some(Vec::new()),
            "re-showing must stay click-through until the new popup actually renders"
        );
        let _ = driver
            .step_frame(2.0 / 60.0, &dispatcher)
            .expect("step nil panel");
        assert_eq!(
            driver.input_region(),
            Some(Vec::new()),
            "popup whose render_panel returns nil must stay click-through"
        );
        assert_eq!(
            rx.try_recv().expect("self-dismiss nil panel"),
            ShellAction::DismissPopout
        );

        // 5. Unknown owner_id (reproducing the pre-fix tray `manage` / `dbusmenu` bug) also
        //    stays click-through and self-dismisses instead of trapping clicks forever.
        {
            let mut p = popups.lock().expect("popups");
            let _ = p.request_anchored_card(
                "nonexistent.owner",
                LogicalRect::from_array([1200.0, 0.0, 48.0, 30.0]),
                (340.0, 320.0),
                (1440.0, 900.0),
                None,
                Instant::now(),
            );
        }
        driver.on_context(&visible_ctx);
        let _ = driver
            .step_frame(3.0 / 60.0, &dispatcher)
            .expect("step unknown owner");
        assert_eq!(driver.input_region(), Some(Vec::new()));
        assert_eq!(
            rx.try_recv().expect("self-dismiss unknown owner"),
            ShellAction::DismissPopout
        );
    }

    #[test]
    fn bundled_kylver_tray_manage_and_backdrop_dismiss_restore_click_through() {
        let bundled_dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
        let hub = ServiceHub::offline();
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let bridge = Arc::new(
            kylver_shell_core::RealHostBridge::new(
                hub.clone(),
                dispatcher.clone(),
                Arc::clone(&popups),
            )
            .with_bar_anchors(Arc::clone(&anchors)),
        );

        let mut mgr = ExtensionManager::with_dirs(bridge.clone(), Some(bundled_dir), None);
        let _ = mgr.discover_and_load();
        assert!(
            mgr.extension_manifest("kylver.tray").is_some(),
            "bundled kylver.tray extension must load"
        );
        bridge.refresh_modal_cache_from(&mgr);
        let mgr = Arc::new(Mutex::new(mgr));
        bridge.attach_extensions(&mgr);
        // Drain any startup actions emitted by unrelated bundled extensions during init.
        while rx.try_recv().is_ok() {}

        anchors.record(kylver_shell_core::BarWidgetAnchor {
            owner_id: "kylver.tray".to_owned(),
            monitor_name: "DP-1".to_owned(),
            monitor_global_id: Some(1),
            section: kylver_shell_core::BarSection::Right,
            order: 0,
            rect: LogicalRect::from_array([1280.0, 0.0, 48.0, 30.0]),
            has_panel: true,
        });

        let snap = Arc::new(hub.snapshot());
        let hidden_ctx = SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (1440.0, 900.0),
            1.0,
            false,
        );
        let surface = LuauPanelSurface::new(
            Arc::clone(&mgr),
            Arc::clone(&popups),
            Arc::clone(&anchors),
            dispatcher.clone(),
        );
        let mut driver =
            ComponentPanelDriver::new(Box::new(surface), hidden_ctx.clone(), dispatcher.clone())
                .expect("create panel driver");
        assert_eq!(driver.input_region(), Some(Vec::new()));

        // 1. Hovering the tray drawer must NOT open luau-panel or block clicks.
        {
            let mut m = mgr.lock().expect("mgr lock");
            m.dispatch_action(
                "kylver.tray",
                "hover_change",
                serde_json::json!({ "hovered": true }),
            )
            .expect("hover enter");
            m.dispatch_action(
                "kylver.tray",
                "hover_change",
                serde_json::json!({ "hovered": false }),
            )
            .expect("hover leave");
        }
        assert!(popups.lock().expect("popups").active().is_none());
        assert!(rx.try_recv().is_err());
        assert_eq!(driver.input_region(), Some(Vec::new()));

        // 2. Clicking the tray chevron (`toggle_manage`) opens `kylver.tray` with sub-panel `manage`.
        {
            let mut m = mgr.lock().expect("mgr lock");
            m.dispatch_action(
                "kylver.tray",
                "toggle_manage",
                serde_json::json!({ "monitor": "DP-1" }),
            )
            .expect("toggle_manage open");
        }
        assert_eq!(
            popups.lock().expect("popups").active_popout_owner(),
            Some("kylver.tray")
        );
        assert_eq!(
            popups.lock().expect("popups").active_content_panel_id(),
            Some("manage")
        );
        assert_eq!(
            rx.try_recv().expect("ShowPanel"),
            ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned())
        );
        assert_eq!(
            rx.try_recv().expect("RequestRedraw"),
            ShellAction::RequestRedraw
        );

        // 3. LuauPanelSurface renders the real `kylver.tray` Manage Tray card (NOT an empty trap!)
        //    and activates full-surface input region so outside clicks hit `luau-panel-backdrop`.
        let visible_ctx = SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        driver.set_visible(true);
        driver.on_context(&visible_ctx);
        let meta = driver
            .step_frame(0.0, &dispatcher)
            .expect("render tray manage panel")
            .expect("commit frame");
        assert!(meta.instance_count > 0);
        assert_eq!(
            driver.input_region(),
            None,
            "rendered tray manage popup must accept backdrop + card input"
        );
        assert!(
            rx.try_recv().is_err(),
            "valid tray manage render must not self-dismiss"
        );

        // 4. Clicking outside the tray card hits `luau-panel-backdrop` and emits DismissPopout!
        driver.on_pointer_move(20.0, 20.0);
        driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, true);
        driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, false);
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step after backdrop click");
        assert_eq!(
            rx.try_recv().expect("backdrop DismissPopout"),
            ShellAction::DismissPopout
        );

        // 5. Hiding after DismissPopout restores empty click-through input region.
        let _ = popups.lock().expect("popups").dismiss();
        driver.set_visible(false);
        driver.on_context(&hidden_ctx);
        assert_eq!(
            driver.input_region(),
            Some(Vec::new()),
            "dismissed tray popup must restore empty click-through input region"
        );

        hub.stop();
    }

    #[test]
    fn luau_panel_and_hud_dynamically_inherit_transparency_glass_and_live_fonts() {
        let mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::new(kylver_luau::NoopHostBridge),
            None,
            None,
        )));
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let dispatcher = ShellDispatcher::noop();

        let make_ctx = |panel_id: &str,
                        surface_opacity: f32,
                        frosted_glass: bool,
                        backdrop_blur: f32,
                        sans: &str,
                        mono: &str,
                        rev: u64| {
            let hub = kylver_services::ServiceHub::offline();
            let mut snap = hub.snapshot();
            snap.theme.tokens.transparency.surface_opacity = surface_opacity;
            snap.theme.tokens.transparency.raised_opacity =
                if surface_opacity >= 1.0 { 1.0 } else { 0.96 };
            snap.theme.tokens.transparency.frosted_glass = frosted_glass;
            snap.theme.tokens.transparency.backdrop_blur = backdrop_blur;
            snap.theme.tokens.typography.sans = sans.to_owned();
            snap.theme.tokens.typography.mono = mono.to_owned();
            snap.theme.revision = rev;
            snap.slices.theme = rev;
            SurfaceContext::new(panel_id, Arc::new(snap), None, (1440.0, 900.0), 1.0, true)
        };

        // 1. LuauPanelSurface mounted via ComponentPanelDriver updates glass_spec and font_families live.
        let panel_surface = LuauPanelSurface::new(
            Arc::clone(&mgr),
            Arc::clone(&popups),
            Arc::clone(&anchors),
            dispatcher.clone(),
        );
        let disabled_ctx = make_ctx(
            LUAU_PANEL_SURFACE_ID,
            1.0,
            false,
            24.0,
            "IBM Plex Sans",
            "Fira Code",
            1,
        );
        let mut panel_driver =
            ComponentPanelDriver::new(Box::new(panel_surface), disabled_ctx, dispatcher.clone())
                .expect("mount LuauPanelSurface");

        // Disabled transparency -> opaque zero-blur glass_spec (never static 16/238).
        let meta_disabled = panel_driver
            .step_frame(0.0, &dispatcher)
            .expect("step disabled")
            .expect("commit disabled");
        assert_eq!(panel_driver.glass_spec(), PanelGlassSpec::default());
        assert_eq!(meta_disabled.glass, PanelGlassSpec::default());

        // Plain translucent (frosted_glass = false, surface_opacity = 0.40) -> blur_px = 0, opacity_u8 = 102.
        let plain_ctx = make_ctx(
            LUAU_PANEL_SURFACE_ID,
            0.40,
            false,
            20.0,
            "Ubuntu",
            "JetBrains Mono",
            2,
        );
        panel_driver.on_context(&plain_ctx);
        let meta_plain = panel_driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step plain")
            .expect("commit plain");
        assert_eq!(
            meta_plain.glass,
            PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 102,
            }
        );
        let (sans, mono) = panel_driver
            .cpu_runtime()
            .runtime()
            .state
            .component
            .font_families(&plain_ctx)
            .expect("LuauPanelSurface font_families");
        assert!(sans.contains("Ubuntu"), "expected Ubuntu in {sans}");
        assert!(
            mono.contains("JetBrains Mono"),
            "expected JetBrains Mono in {mono}"
        );

        // Frosted translucent (frosted_glass = true, backdrop_blur = 22.0, surface_opacity = 0.60).
        let frosted_ctx = make_ctx(
            LUAU_PANEL_SURFACE_ID,
            0.60,
            true,
            22.0,
            "Source Sans 3",
            "Hack",
            3,
        );
        panel_driver.on_context(&frosted_ctx);
        let meta_frosted = panel_driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step frosted")
            .expect("commit frosted");
        assert_eq!(
            meta_frosted.glass,
            PanelGlassSpec {
                blur_px: 22,
                opacity_u8: 153,
            }
        );

        // 2. LuauHudSurface keeps zero-blur full-surface alpha (`PanelGlassSpec::default()`) even
        //    under frosted themes so fullscreen HUD containers never blur the entire display or
        //    block KMS overlay promotion, while still live-propagating font families.
        let hud_surface = LuauHudSurface::new(Arc::clone(&mgr), dispatcher.clone());
        let hud_disabled = make_ctx(
            LUAU_HUD_SURFACE_ID,
            1.0,
            false,
            18.0,
            "IBM Plex Sans",
            "Fira Code",
            1,
        );
        let mut hud_driver =
            ComponentPanelDriver::new(Box::new(hud_surface), hud_disabled, dispatcher.clone())
                .expect("mount LuauHudSurface");
        assert_eq!(hud_driver.glass_spec(), PanelGlassSpec::default());

        let hud_frosted = make_ctx(
            LUAU_HUD_SURFACE_ID,
            0.50,
            true,
            18.0,
            "Cantarell",
            "Cascadia Code",
            2,
        );
        hud_driver.on_context(&hud_frosted);
        let hud_meta = hud_driver
            .step_frame(0.0, &dispatcher)
            .expect("step hud frosted")
            .expect("commit hud frosted");
        assert_eq!(
            hud_meta.glass,
            PanelGlassSpec::default(),
            "fullscreen LuauHudSurface must keep blur_px=0, opacity_u8=255 even under frosted themes"
        );
        let (hud_sans, hud_mono) = hud_driver
            .cpu_runtime()
            .runtime()
            .state
            .component
            .font_families(&hud_frosted)
            .expect("LuauHudSurface font_families");
        assert!(hud_sans.contains("Cantarell"));
        assert!(hud_mono.contains("Cascadia Code"));
    }
}
