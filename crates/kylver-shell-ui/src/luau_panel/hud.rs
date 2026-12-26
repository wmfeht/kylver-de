// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_luau::{ExtensionKind, ExtensionManager, ExtensionStatus, OverlayCtx};
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    ComponentHost, KeyboardMode, LUAU_HUD_SURFACE_ID, PanelRole, ShellAction, ShellComponent,
    ShellDispatcher, SurfaceContext, SurfaceLayer, SurfacePlacement, SurfaceSpec,
};
use rune::{Cx, El, el};

use super::LUAU_OVERLAY_SLICES;
use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, RenderViewCtx, ScaledImagePool, default_image_cache,
    render_view_node,
};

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
    #[must_use]
    pub fn new(extensions: Arc<Mutex<ExtensionManager>>, dispatcher: ShellDispatcher) -> Self {
        Self {
            extensions,
            image_pool: default_image_cache(),
            dispatcher,
        }
    }

    fn hud_handles(&self) -> Vec<kylver_luau::ExtensionHandle> {
        let collect = |mgr: &ExtensionManager| {
            mgr.extension_handles()
                .into_iter()
                .filter(|h| h.status() == ExtensionStatus::Active && h.has_kind(ExtensionKind::Hud))
                .collect()
        };
        match self.extensions.try_lock() {
            Ok(mgr) => collect(&mgr),
            Err(std::sync::TryLockError::Poisoned(p)) => collect(&p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => Vec::new(),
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
        let action_sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(
            Arc::clone(&self.extensions),
            self.dispatcher.clone(),
        ));
        let mut root = el().key("luau-hud-root").w_full().h_full();
        for handle in self.hud_handles() {
            let disp = self.dispatcher.clone();
            if let Some(view_node) = handle.render_hud_with_timeout(
                &overlay_ctx,
                kylver_luau::DEFAULT_BAR_RENDER_WAIT,
                move || {
                    disp.dispatch(ShellAction::RequestRedraw);
                },
            ) {
                let render_ctx =
                    RenderViewCtx::panel(&look, handle.id().to_owned(), Arc::clone(&action_sink))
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
