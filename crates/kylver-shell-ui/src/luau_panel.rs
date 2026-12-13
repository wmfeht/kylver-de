//! Anchored Luau popup panel surface ([`LuauPanelSurface`]) and non-interactive HUD / OSD
//! overlay surface ([`LuauHudSurface`]).

use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_kit::panel_ui::{PanelStyle, panel_card_frame_with_effects};
use kylver_luau::{ExtensionKind, ExtensionManager, ExtensionStatus, OverlayCtx, PanelCtx};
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
        }
    }

    fn active_owner_and_rect(&self, ctx: &SurfaceContext) -> Option<(String, LogicalRect)> {
        let popups = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = popups.active()?;
        let owner = active.kind.owner_id().to_owned();
        let mut rect = active.kind.card_rect();
        if !rect.width.is_finite() || rect.width < 120.0 {
            let output_size = ctx.output_size();
            let bar_edge = ctx.snapshot.config.bar.position;
            let bar_h = (ctx.snapshot.theme.tokens.space.bar_height
                * ctx.snapshot.config.bar.bar_height_scale)
                .max(24.0);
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
            rect = LogicalRect {
                x: (anchor.x + anchor.width - 360.0).clamp(8.0, (output_size.0 - 368.0).max(8.0)),
                y: bar_h + 8.0,
                width: 360.0,
                height: 420.0,
            };
        }
        Some((owner, rect))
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

    fn on_hide(&mut self) {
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
        let Some((owner_id, card_rect)) = self.active_owner_and_rect(ctx) else {
            return el().w_full().h_full();
        };

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let panel_style = PanelStyle::from_look(&look);
        let output_size = ctx.output_size();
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
        let card_y = if card_rect.y.is_finite() {
            card_rect.y.max(0.0)
        } else {
            38.0
        };
        // `panel_card_frame_with_effects` applies 14px padding + 1px border on each side (30px
        // total); pass the exact inner content width and available inner height so Luau panel rows
        // never clip or overflow the viewport.
        let inner_content_width = (outer_width - 30.0).max(190.0);
        let available_outer_height = (output_size.1 - card_y - 8.0).max(200.0);
        let inner_max_height = (available_outer_height - 30.0).max(170.0);
        let panel_ctx = PanelCtx {
            monitor_name: ctx.output_name().unwrap_or("primary").to_owned(),
            panel_id: Some(owner_id.clone()),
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
            return el().w_full().h_full();
        };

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
            font_scale: 1.0,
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
}
