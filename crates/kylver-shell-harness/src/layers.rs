//! Compose the bar, interactive overlays, HUDs and tooltip in paint order.
use super::{BarMode, ShellHarnessComponent};
use kylver_kit::look::KylverLook;
use kylver_shell_core::{
    BarEdge, ComponentHost, LogicalRect, ShellComponent, SurfaceContext, SurfacePlacement,
    compute_bar_bleed_insets,
};
use kylver_shell_ui::notification_toasts_should_be_visible;
use rune::{Color, Cx, El, SurfaceFit, TextStyle, el, text};
use std::sync::Arc;

impl ShellHarnessComponent {
    pub(super) fn compose_view(&self, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El {
        let live_ctx = self.effective_context(ctx);
        let ctx = &live_ctx;
        let look = KylverLook::from_tokens(&ctx.snapshot.theme.tokens);
        let root_el = self.bar_layer(ctx, cx, &look);
        let root_el = self.interactive_layers(root_el, ctx, cx);
        let mut root_el = self.hud_layers(root_el, ctx, cx);
        if let Some(tip) = self.tooltip_view(&look) {
            root_el = root_el.child(tip);
        }

        root_el
    }

    fn bar_layer(&self, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>, look: &KylverLook) -> El {
        let (bar_rect, _edge, _thickness, _floating) = self.current_bar_geometry(ctx);

        let mut bar_ctx = ctx.clone();
        bar_ctx.logical_size = (bar_rect.width, bar_rect.height);

        let bar_content = match self.bar_mode {
            BarMode::StatusBar => self.status_bar.view(&bar_ctx, cx),
            BarMode::LuauStatusBar => {
                if let Some(bar) = self.luau_status_bar.as_ref() {
                    bar.view(&bar_ctx, cx)
                } else {
                    self.status_bar.view(&bar_ctx, cx)
                }
            }
        };

        el().key("harness-root")
            .w_full()
            .h_full()
            .child(self.backdrop_view(look))
            .child(
                el().key("harness-bar-layer")
                    .absolute(bar_rect.x, bar_rect.y)
                    .size(bar_rect.width, bar_rect.height)
                    .child(bar_content),
            )
    }

    fn interactive_layers(
        &self,
        mut root_el: El,
        ctx: &SurfaceContext,
        cx: &mut Cx<ComponentHost>,
    ) -> El {
        let has_active_popout = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .is_some();
        if has_active_popout && let Some(panel) = self.luau_panel.as_ref() {
            root_el = root_el.child(
                el().key("harness-panel-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(panel.view(ctx, cx)),
            );
        }

        if self.action_loop.launcher_visible {
            root_el = root_el.child(
                el().key("harness-launcher-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(self.start_menu.view(ctx, cx)),
            );
        }

        if self.active_modal.is_open()
            && let Some(modal) = self.luau_modal.as_ref()
        {
            root_el = root_el.child(
                el().key("harness-modal-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(modal.view(ctx, cx)),
            );
        }
        root_el
    }

    fn hud_layers(&self, mut root_el: El, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El {
        if let Some(hud) = self.luau_hud.as_ref() {
            root_el = root_el.child(
                el().key("harness-hud-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(hud.view(ctx, cx)),
            );
        }

        if self.action_loop.toasts_visible && notification_toasts_should_be_visible(&ctx.snapshot) {
            root_el = root_el.child(
                el().key("harness-toasts-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(self.toasts.view(ctx, cx)),
            );
        }

        if self.action_loop.capture_hud_visible {
            root_el = root_el.child(
                el().key("harness-capture-hud-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(self.capture_hud.view(ctx, cx)),
            );
        }
        root_el
    }

    fn current_bar_geometry(&self, ctx: &SurfaceContext) -> (LogicalRect, BarEdge, f32, bool) {
        let look = KylverLook::from_tokens(&ctx.snapshot.theme.tokens);
        let bar_cfg = &ctx.snapshot.config.bar;
        let edge = bar_cfg.position;
        let floating = bar_cfg.floating;
        let thickness =
            (ctx.snapshot.theme.tokens.space.bar_height * bar_cfg.bar_height_scale).max(24.0);
        let output_size = ctx.output_size();
        let bar_fx = look.effects.for_bar();
        let bleed = compute_bar_bleed_insets(
            edge,
            output_size,
            floating.then_some((10.0, 6.0)),
            bar_fx.max_bleed_px(),
        );
        let base_rect = SurfacePlacement::Bar {
            edge,
            thickness,
            floating_margin_x: 10.0,
            floating_margin_y: 6.0,
        }
        .resolve_rect(output_size, floating);

        let expanded = match edge {
            BarEdge::Top => LogicalRect {
                x: (base_rect.x - bleed.side).max(0.0),
                y: (base_rect.y - bleed.outer).max(0.0),
                width: (base_rect.width + 2.0 * bleed.side).min(output_size.0),
                height: (base_rect.height + bleed.outer + bleed.inward).min(output_size.1),
            },
            BarEdge::Bottom => LogicalRect {
                x: (base_rect.x - bleed.side).max(0.0),
                y: (base_rect.y - bleed.inward).max(0.0),
                width: (base_rect.width + 2.0 * bleed.side).min(output_size.0),
                height: (base_rect.height + bleed.outer + bleed.inward).min(output_size.1),
            },
            BarEdge::Left => LogicalRect {
                x: (base_rect.x - bleed.outer).max(0.0),
                y: (base_rect.y - bleed.side).max(0.0),
                width: (base_rect.width + bleed.outer + bleed.inward).min(output_size.0),
                height: (base_rect.height + 2.0 * bleed.side).min(output_size.1),
            },
            BarEdge::Right => LogicalRect {
                x: (base_rect.x - bleed.inward).max(0.0),
                y: (base_rect.y - bleed.side).max(0.0),
                width: (base_rect.width + bleed.outer + bleed.inward).min(output_size.0),
                height: (base_rect.height + 2.0 * bleed.side).min(output_size.1),
            },
        };
        (expanded, edge, thickness, floating)
    }

    fn effective_context(&self, base: &SurfaceContext) -> SurfaceContext {
        let mut ctx = base.clone();
        ctx.snapshot = Arc::new(self.hub.snapshot());
        ctx.active_popout_owner = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned)
            .or_else(|| {
                self.action_loop
                    .launcher_visible
                    .then(|| "launcher".to_owned())
            });
        ctx.logical_size = self.config.viewport_size;
        ctx.scale = self.config.scale;
        ctx
    }

    fn backdrop_view(&self, look: &KylverLook) -> El {
        let base_color = Color {
            r: (look.bg_base.r * 0.65).clamp(0.0, 1.0),
            g: (look.bg_base.g * 0.70).clamp(0.0, 1.0),
            b: (look.bg_base.b * 0.85).clamp(0.0, 1.0),
            a: 1.0,
        };
        let base = el()
            .key("harness-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(base_color);

        if let Some(pixels) = self.wallpaper_pixels.as_ref() {
            return base.child(
                el().key("harness-wallpaper")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .pixels_fit(pixels, SurfaceFit::Fill),
            );
        }

        base
    }

    fn tooltip_view(&self, look: &KylverLook) -> Option<El> {
        let (_owner, label) = self.action_loop.active_tooltip.as_ref()?;
        Some(
            el().key("harness-tooltip")
                .absolute(16.0, 40.0)
                .px(8.0)
                .py(4.0)
                .radius(look.round(6.0))
                .fill(look.bg_overlay)
                .border(1.0, look.border_base)
                .child(
                    text(label.clone())
                        .font(TextStyle::new(11.0, 500.0))
                        .color(look.text_strong),
                ),
        )
    }
}
