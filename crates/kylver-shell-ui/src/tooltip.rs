//! Click-through floating bar/panel tooltip overlay (`panel_id = "bar-tooltip"`).
//!
//! Backed by a shared [`Arc<TooltipManager>`] synchronized with `ShellHost`, mounted on
//! `SurfaceLayer::Overlay` with `PanelRole::Hud` (click-through pointer pass-through in
//! `kylver-compositor`) and `KeyboardMode::None`.

use std::sync::Arc;

use kylver_kit::look::KylverLook;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    ComponentHost, LogicalRect, ShellComponent, SurfaceContext, SurfaceSpec, TOOLTIP_BORDER_WIDTH,
    TOOLTIP_PAD_X, TOOLTIP_PAD_Y, TOOLTIP_SURFACE_ID, TooltipManager,
};
use rune::{Color, Cx, El, el, text};

use crate::lock_screen::{composite_srgb_over, linear_contrast_ratio};

/// Reactive [`ServiceSlice`] domains subscribed to by [`TooltipSurface`].
pub const TOOLTIP_SLICES: [ServiceSlice; 2] = [ServiceSlice::Theme, ServiceSlice::Config];

/// Minimum WCAG 2.1 AA normal-text contrast ratio enforced on tooltip labels (`4.5:1`).
pub const MIN_TOOLTIP_CONTRAST_RATIO: f32 = 4.5;

/// Contrast-verified surface, border, and label ink colors for [`TooltipSurface`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TooltipPalette {
    /// Translucent popover background fill (`bg_overlay` at 96% alpha).
    pub bg: Color,
    /// Hairline border stroke (`border_base`).
    pub border: Color,
    /// Foreground label ink guaranteed `>= 4.5:1` WCAG contrast against `bg`.
    pub fg: Color,
}

/// Resolves WCAG-compliant `(bg, border, fg)` colors for a floating tooltip from `look`.
///
/// Uses `bg = look.kit.alpha(look.bg_overlay, 0.96)`, `border = look.border_base`, and
/// `fg = look.text_strong` when it satisfies [`MIN_TOOLTIP_CONTRAST_RATIO`] (`>= 4.5:1`) against
/// `bg` composited over `look.bg_base`, falling back to high-contrast theme or black/white ink
/// when a custom theme produces low contrast.
#[must_use]
pub fn resolve_tooltip_palette(look: &KylverLook) -> TooltipPalette {
    let bg = look.kit.alpha(look.bg_overlay, 0.96);
    let border = look.border_base;
    let opaque_base = composite_srgb_over(look.bg_base, Color::BLACK);
    let effective_bg = composite_srgb_over(bg, opaque_base);
    let contrast = |ink: Color| linear_contrast_ratio(Color { a: 1.0, ..ink }, effective_bg);

    let preferred = Color {
        a: 1.0,
        ..look.text_strong
    };
    let fg = if contrast(preferred) >= MIN_TOOLTIP_CONTRAST_RATIO {
        preferred
    } else {
        let mut best = preferred;
        let mut best_ratio = contrast(best);
        for candidate in [look.kit.c.text_inverse, look.text_base] {
            let opaque = Color {
                a: 1.0,
                ..candidate
            };
            let ratio = contrast(opaque);
            if ratio > best_ratio {
                best = opaque;
                best_ratio = ratio;
            }
        }
        if best_ratio >= MIN_TOOLTIP_CONTRAST_RATIO {
            best
        } else if contrast(Color::WHITE) >= contrast(Color::BLACK) {
            Color::WHITE
        } else {
            Color::BLACK
        }
    };

    TooltipPalette { bg, border, fg }
}

/// Click-through floating bar/panel tooltip [`ShellComponent`] (`panel_id = "bar-tooltip"`).
pub struct TooltipSurface {
    tooltips: Arc<TooltipManager>,
}

impl std::fmt::Debug for TooltipSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TooltipSurface")
            .field("visible", &self.tooltips.is_visible())
            .finish_non_exhaustive()
    }
}

impl TooltipSurface {
    /// Creates a new [`TooltipSurface`] synchronized with `tooltips`.
    #[must_use]
    pub fn new(tooltips: Arc<TooltipManager>) -> Self {
        Self { tooltips }
    }

    /// Returns the canonical panel identifier (`"bar-tooltip"`).
    #[must_use]
    pub const fn panel_id() -> &'static str {
        TOOLTIP_SURFACE_ID
    }

    /// Returns a reference to the shared [`TooltipManager`].
    #[must_use]
    pub const fn tooltips(&self) -> &Arc<TooltipManager> {
        &self.tooltips
    }

    /// Returns the active clamped output-local tooltip rectangle, or a 1×1 sentinel when idle.
    #[must_use]
    pub fn desired_geometry(&self, _output_size: (f32, f32), _floating: bool) -> LogicalRect {
        self.tooltips.active_rect().unwrap_or(LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        })
    }
}

impl ShellComponent for TooltipSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec::tooltip()
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &TOOLTIP_SLICES
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let Some(snap) = self.tooltips.active_snapshot() else {
            return el();
        };

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let palette = resolve_tooltip_palette(&look);
        let border_width = if snap.border_width.is_finite() {
            snap.border_width.max(0.0)
        } else {
            TOOLTIP_BORDER_WIDTH
        };
        let corner_radius = look.round(if snap.corner_radius.is_finite() {
            snap.corner_radius.max(0.0)
        } else {
            6.0
        });

        el().key("floating-tooltip-root")
            .w_full()
            .h_full()
            .center()
            .px(TOOLTIP_PAD_X)
            .py(TOOLTIP_PAD_Y)
            .fill(palette.bg)
            .border(border_width, palette.border)
            .radius(corner_radius)
            .instant_changes()
            .child(
                text(&snap.text)
                    .font(look.kit.ty.small.lh(14.0))
                    .color(palette.fg)
                    .align(rune::Align::Center),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use kylver_services::ServiceHub;
    use kylver_shell_core::{
        BarEdge, ComponentPanelDriver, KeyboardMode, PanelDriver, PanelRole, ShellDispatcher,
        SurfaceLayer, TOOLTIP_INITIAL_DELAY, TooltipRequest,
    };
    use kylver_tokens::{bundled_preset_names, preset_by_name};

    use super::*;

    #[test]
    fn tooltip_surface_spec_and_slices_are_click_through_overlay_hud() {
        let mgr = Arc::new(TooltipManager::new());
        let surface = TooltipSurface::new(mgr);
        let spec = surface.spec();

        assert_eq!(TooltipSurface::panel_id(), TOOLTIP_SURFACE_ID);
        assert_eq!(spec.panel_id, "bar-tooltip");
        assert_eq!(spec.role, PanelRole::Hud);
        assert_eq!(spec.layer, SurfaceLayer::Overlay);
        assert_eq!(spec.keyboard_mode, KeyboardMode::None);
        assert!(!spec.initially_visible);
        assert_eq!(spec.glass_blur_px, 0);
        assert_eq!(spec.glass_opacity_u8, u8::MAX);
        assert_eq!(
            surface.interested_slices(),
            &[ServiceSlice::Theme, ServiceSlice::Config]
        );
    }

    #[test]
    fn tooltip_surface_renders_empty_when_idle_and_non_zero_instances_when_active() {
        let mgr = Arc::new(TooltipManager::new());
        let surface = TooltipSurface::new(Arc::clone(&mgr));
        assert_eq!(
            surface.desired_geometry((1920.0, 1080.0), false),
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            }
        );

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (180.0, 30.0),
            1.0,
            false,
        );
        let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, ShellDispatcher::noop())
            .expect("create tooltip panel driver");

        // Inactive tooltip renders empty element with zero instances.
        let idle_meta = driver
            .step_frame(0.0, &ShellDispatcher::noop())
            .expect("step idle tooltip")
            .expect("initial idle frame");
        assert_eq!(
            idle_meta.instance_count, 0,
            "idle tooltip must emit zero Rune instances"
        );

        // Activate a tooltip via TooltipManager and verify non-zero instances and glyph atlas rows.
        let t0 = Instant::now();
        let req = TooltipRequest {
            owner_id: "bar-launcher-btn".to_owned(),
            text: "Start Menu (Mod+Space)".to_owned(),
            anchor_rect: LogicalRect {
                x: 8.0,
                y: 0.0,
                width: 28.0,
                height: 30.0,
            },
            bar_edge: BarEdge::Top,
            is_panel: false,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(1),
        };
        let _ = mgr.hover_enter(req, t0);
        let _ = mgr.tick(t0 + TOOLTIP_INITIAL_DELAY);

        let rect = mgr.active_rect().expect("active tooltip rect");
        driver.set_viewport((rect.width, rect.height), 1.0);
        driver.set_visible(true);
        let active_ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            snap,
            None,
            (rect.width, rect.height),
            1.0,
            true,
        );
        driver.on_context(&active_ctx);
        let active_meta = driver
            .step_frame(1.0 / 60.0, &ShellDispatcher::noop())
            .expect("step active tooltip")
            .expect("active tooltip commit");
        assert!(
            active_meta.instance_count > 0,
            "active tooltip must emit non-zero Rune instances"
        );
        assert!(
            active_meta.atlas_dirty_y_end > active_meta.atlas_dirty_y_start,
            "active tooltip must rasterize tooltip label glyphs into the R8 atlas"
        );
    }

    #[test]
    fn tooltip_palette_meets_wcag_aa_contrast_across_all_bundled_presets_and_hostile_custom_theme()
    {
        let names = bundled_preset_names();
        assert!(!names.is_empty(), "expected bundled theme presets");

        for name in names {
            let tokens =
                preset_by_name(name).unwrap_or_else(|| panic!("bundled preset `{name}` must load"));
            let look = KylverLook::from_tokens(&tokens);
            let palette = resolve_tooltip_palette(&look);
            let effective_bg =
                composite_srgb_over(palette.bg, composite_srgb_over(look.bg_base, Color::BLACK));
            let ratio = linear_contrast_ratio(palette.fg, effective_bg);
            assert!(
                ratio >= MIN_TOOLTIP_CONTRAST_RATIO,
                "preset `{name}` tooltip contrast {ratio:.2}:1 must be >= {MIN_TOOLTIP_CONTRAST_RATIO}:1"
            );
        }

        // Hostile custom theme where text_strong matches bg_overlay (1:1 contrast): fallback must
        // still guarantee >= 4.5:1 contrast.
        let mut hostile = KylverLook::default();
        hostile.bg_overlay = Color {
            r: 0.25,
            g: 0.25,
            b: 0.25,
            a: 1.0,
        };
        hostile.bg_base = hostile.bg_overlay;
        hostile.text_strong = hostile.bg_overlay;
        hostile.text_base = hostile.bg_overlay;
        hostile.kit.c.text_inverse = hostile.bg_overlay;

        let palette = resolve_tooltip_palette(&hostile);
        let effective_bg = composite_srgb_over(
            palette.bg,
            composite_srgb_over(hostile.bg_base, Color::BLACK),
        );
        let ratio = linear_contrast_ratio(palette.fg, effective_bg);
        assert!(
            ratio >= MIN_TOOLTIP_CONTRAST_RATIO,
            "hostile custom theme fallback contrast {ratio:.2}:1 must be >= {MIN_TOOLTIP_CONTRAST_RATIO}:1"
        );
    }
}
