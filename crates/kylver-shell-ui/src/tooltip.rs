// SPDX-License-Identifier: MIT

//! Click-through floating bar/panel tooltip overlay (`panel_id = "bar-tooltip"`).
//!
//! Backed by a shared [`Arc<TooltipManager>`] synchronized with `ShellHost`, mounted on
//! `SurfaceLayer::Overlay` with `PanelRole::Hud` (click-through pointer pass-through in
//! `kylver-compositor`) and `KeyboardMode::None`.

use std::sync::Arc;

use kylver_kit::look::KylverLook;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    ComponentHost, LogicalRect, PanelBlurRect, ShellComponent, SurfaceContext, SurfaceSpec,
    TOOLTIP_BORDER_WIDTH, TOOLTIP_PAD_X, TOOLTIP_PAD_Y, TOOLTIP_SURFACE_ID, TooltipManager,
    normalize_tooltip_text, tooltip_text_style,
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
/// Uses `bg = look.transparency.panel_fill(look.bg_overlay)`,
/// `border = look.transparency.frosted_border(look.border_base)`, and `fg = look.text_strong`
/// when it satisfies [`MIN_TOOLTIP_CONTRAST_RATIO`] (`>= 4.5:1`) against `bg` composited over
/// `look.bg_base`, falling back to high-contrast theme or black/white ink when a custom theme
/// produces low contrast.
#[must_use]
pub fn resolve_tooltip_palette(look: &KylverLook) -> TooltipPalette {
    let bg = look.transparency.panel_fill(look.bg_overlay);
    let border = look.transparency.frosted_border(look.border_base);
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

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        crate::panel_glass_spec_from_look(&look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(&look, None))
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        self.tooltips
            .set_typography(look.font_scale(), Some(look.families.sans.as_str()));
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let Some(snap) = self.tooltips.active_snapshot() else {
            return el();
        };
        let label = normalize_tooltip_text(&snap.text);
        if label.is_empty() {
            return el();
        }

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
        let text_style = tooltip_text_style(snap.font_scale, snap.font_family.as_deref());

        el().key("floating-tooltip-root")
            .w_full()
            .h_full()
            .center()
            .px(TOOLTIP_PAD_X)
            .py(TOOLTIP_PAD_Y)
            .fill(palette.bg)
            .border(border_width, palette.border)
            .border_layout()
            .radius(corner_radius)
            .clip_rounded(corner_radius)
            .instant_changes()
            .child(
                text(&label)
                    .key("floating-tooltip-label")
                    .w_full()
                    .min_w(0.0)
                    .shrink()
                    .font(text_style)
                    .color(palette.fg)
                    .align(rune::Align::Center)
                    .wrap_anywhere(),
            )
    }

    fn has_custom_blur_rect(&self) -> bool {
        true
    }

    fn blur_rect(
        &self,
        ctx: &SurfaceContext,
        _elements: &[rune::ElementInfo],
    ) -> Option<PanelBlurRect> {
        if !ctx.visible {
            return None;
        }
        let snap = self.tooltips.active_snapshot()?;
        if normalize_tooltip_text(&snap.text).is_empty() {
            return None;
        }
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let corner_radius = look.round(if snap.corner_radius.is_finite() {
            snap.corner_radius.max(0.0)
        } else {
            6.0
        });
        crate::panel_blur_rect_from_f32(
            [0.0, 0.0, ctx.logical_size.0, ctx.logical_size.1],
            corner_radius,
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

    fn activate_launcher_tooltip(mgr: &TooltipManager) {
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
        activate_launcher_tooltip(&mgr);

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

    struct MeasuredPads {
        bg_w: f32,
        bg_h: f32,
        top: f32,
        bottom: f32,
        left: f32,
        right: f32,
        glyph_count: usize,
    }

    fn measure_rendered(
        snap: &Arc<kylver_services::ShellSnapshot>,
        text_str: &str,
        scale: f32,
    ) -> MeasuredPads {
        use kylver_shell_core::CpuPanelRuntime;
        let mgr = Arc::new(TooltipManager::new());
        mgr.set_style_from_tokens(&snap.theme.tokens);
        let t0 = Instant::now();
        let req = TooltipRequest {
            owner_id: "bar-item".to_owned(),
            text: text_str.to_owned(),
            anchor_rect: LogicalRect {
                x: 200.0,
                y: 0.0,
                width: 30.0,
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

        let ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::clone(snap),
            None,
            (rect.width, rect.height),
            scale,
            true,
        );
        let host = ComponentHost::new(
            Box::new(TooltipSurface::new(Arc::clone(&mgr))),
            ctx,
            ShellDispatcher::noop(),
        );
        let mut rt = CpuPanelRuntime::new(
            TOOLTIP_SURFACE_ID,
            host,
            |h, cx| h.component.view(&h.ctx, cx),
            (rect.width, rect.height),
            scale,
        )
        .expect("create tooltip CpuPanelRuntime");
        let _ = rt
            .step_frame(0.0, Default::default())
            .expect("step tooltip frame");

        measure_padding(rt.instances(), scale)
    }

    fn measure_padding(instances: &[rune::render::Instance], scale: f32) -> MeasuredPads {
        use rune::render::Kind;

        let mut bg_rect = None;
        let mut glyph_min_x = f32::INFINITY;
        let mut glyph_max_x = f32::NEG_INFINITY;
        let mut glyph_min_y = f32::INFINITY;
        let mut glyph_max_y = f32::NEG_INFINITY;
        let mut glyph_count = 0usize;

        for inst in instances {
            let kind = inst.params[1] as u8;
            if kind == Kind::Rect.as_u8() {
                bg_rect = Some(inst.rect);
            } else if kind == Kind::Glyph.as_u8() {
                glyph_count += 1;
                let [gx, gy, gw, gh] = inst.rect;
                glyph_min_x = glyph_min_x.min(gx);
                glyph_max_x = glyph_max_x.max(gx + gw);
                glyph_min_y = glyph_min_y.min(gy);
                glyph_max_y = glyph_max_y.max(gy + gh);
            }
        }

        let bg = bg_rect.expect("tooltip background rect instance");
        MeasuredPads {
            bg_w: bg[2] / scale,
            bg_h: bg[3] / scale,
            top: (glyph_min_y - bg[1]) / scale,
            bottom: (bg[1] + bg[3] - glyph_max_y) / scale,
            left: (glyph_min_x - bg[0]) / scale,
            right: (bg[0] + bg[2] - glyph_max_x) / scale,
            glyph_count,
        }
    }

    fn assert_balanced_padding(p: MeasuredPads, text_str: &str, font: (&str, f32), scale: f32) {
        let (font_family, font_base) = font;
        assert!(
            p.glyph_count > 0,
            "expected rendered glyphs for {text_str:?} ({font_family}, {font_base}pt, {scale}x)"
        );
        assert!(
            p.top >= 6.0 && p.bottom >= 6.0,
            "vertical padding clipped for {text_str:?} ({font_family}, {font_base}pt, {scale}x): top={:.2}, bottom={:.2}",
            p.top,
            p.bottom
        );
        assert!(
            p.left >= 8.0 && p.right >= 8.0,
            "horizontal padding clipped for {text_str:?} ({font_family}, {font_base}pt, {scale}x): left={:.2}, right={:.2}",
            p.left,
            p.right
        );
        assert!(
            (p.bottom - p.top).abs() <= 3.5,
            "unbalanced vertical padding for {text_str:?} ({font_family}, {font_base}pt, {scale}x): top={:.2}, bottom={:.2} (diff={:.2})",
            p.top,
            p.bottom,
            p.bottom - p.top
        );
        assert!(
            (p.right - p.left).abs() <= 2.5,
            "unbalanced horizontal padding for {text_str:?} ({font_family}, {font_base}pt, {scale}x): left={:.2}, right={:.2}",
            p.left,
            p.right
        );
    }

    fn assert_trimmed_padding(snap: &Arc<kylver_services::ShellSnapshot>, scale: f32) {
        // Trailing newlines and outer blank lines must render identically to trimmed text
        // (regression guard against excessive bottom padding from empty trailing rows).
        for (dirty, clean) in [
            (
                "Audio · Built-in Speaker (65%)\n",
                "Audio · Built-in Speaker (65%)",
            ),
            ("Line 1\nLine 2\n", "Line 1\nLine 2"),
            ("A\n\n", "A"),
        ] {
            let p_dirty = measure_rendered(snap, dirty, scale);
            let p_clean = measure_rendered(snap, clean, scale);
            assert!(
                (p_dirty.bg_w - p_clean.bg_w).abs() < 0.01
                    && (p_dirty.bg_h - p_clean.bg_h).abs() < 0.01
                    && (p_dirty.top - p_clean.top).abs() < 0.01
                    && (p_dirty.bottom - p_clean.bottom).abs() < 0.01,
                "dirty {dirty:?} must match clean {clean:?}: dirty=({:.1}x{:.1}, T={:.2}, B={:.2}) vs clean=({:.1}x{:.1}, T={:.2}, B={:.2})",
                p_dirty.bg_w,
                p_dirty.bg_h,
                p_dirty.top,
                p_dirty.bottom,
                p_clean.bg_w,
                p_clean.bg_h,
                p_clean.top,
                p_clean.bottom
            );
        }
    }

    #[test]
    fn tooltip_surface_renders_balanced_padding_across_variants_scales_and_fonts() {
        let samples = [
            "Hello",
            "Volume 65%",
            "Start Menu (Mod+Space)",
            "Workspace 1 (Scroll) — Click to cycle layout",
            "2026-12-13 · 16:00:00 (click for calendar · right-click to cycle format)",
            "Screenshot Overlay (Print / Mod+Shift+S)\nLeft-click: select area · Right-click: Capture panel",
            "Record Video (Mod+Shift+R)\nLeft-click: open Video overlay · Middle-click: quick record screen · Right-click: Capture panel",
            "Bluetooth · Connected\nWH-1000XM5 (80%)\nMX Master 3S",
            "Audio · Built-in Speaker (65%)\n",
            "Line 1\nLine 2\n",
            "A\n\n",
            "\n\n  Trimmed  \n\n",
            "/home/user/Pictures/Screenshots/2026-12-13_very_long_unbreakable_capture_filename_with_extra_segments.png",
        ];

        let hub = ServiceHub::offline();
        for (font_family, font_base, scale) in [
            ("Inter", 12.0_f32, 1.0_f32),
            ("Inter", 12.0_f32, 1.5_f32),
            ("Inter", 12.0_f32, 2.0_f32),
            ("Inter", 15.0_f32, 1.0_f32),
            ("Inter", 18.0_f32, 2.0_f32),
            ("DejaVu Sans", 12.0_f32, 1.0_f32),
            ("Liberation Sans", 12.0_f32, 1.0_f32),
            ("DejaVu Sans Mono", 12.0_f32, 1.0_f32),
        ] {
            let mut snap = hub.snapshot();
            snap.theme.tokens.typography.base_size = font_base;
            snap.theme.tokens.typography.sans = font_family.to_owned();
            let snap = Arc::new(snap);

            for text_str in samples {
                let p = measure_rendered(&snap, text_str, scale);
                assert_balanced_padding(p, text_str, (font_family, font_base), scale);
            }
            assert_trimmed_padding(&snap, scale);
        }
    }

    #[test]
    fn tooltip_surface_on_context_syncs_typography_to_manager() {
        let mgr = Arc::new(TooltipManager::new());
        let mut surface = TooltipSurface::new(Arc::clone(&mgr));
        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.theme.tokens.typography.base_size = 18.0;
        snap.theme.tokens.typography.sans = "DejaVu Sans".to_owned();
        let ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::new(snap),
            None,
            (180.0, 40.0),
            1.0,
            true,
        );
        surface.on_context(&ctx);

        let style = mgr.tooltip_style();
        assert!((style.font_scale - 1.5).abs() < 1e-4);
        assert_eq!(style.font_family.as_deref(), Some("DejaVu Sans"));
    }

    #[test]
    fn tooltip_surface_dynamically_inherits_transparency_glass_and_fonts() {
        let mgr = Arc::new(TooltipManager::new());
        let surface = TooltipSurface::new(mgr);
        let dispatcher = ShellDispatcher::noop();
        let hub = ServiceHub::offline();

        let mut opaque_snap = hub.snapshot();
        opaque_snap.theme.tokens.transparency.surface_opacity = 1.0;
        opaque_snap.theme.tokens.transparency.raised_opacity = 1.0;
        opaque_snap.theme.tokens.transparency.frosted_glass = false;
        opaque_snap.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
        opaque_snap.theme.revision = 1;
        let opaque_look = KylverLook::from_tokens(&opaque_snap.theme.tokens);
        assert!(
            (resolve_tooltip_palette(&opaque_look).bg.a - 1.0).abs() < 1e-4,
            "disabled transparency must yield fully opaque tooltip background"
        );

        let opaque_ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::new(opaque_snap.clone()),
            None,
            (180.0, 30.0),
            1.0,
            true,
        );
        let mut driver =
            ComponentPanelDriver::new(Box::new(surface), opaque_ctx, dispatcher.clone())
                .expect("mount TooltipSurface");
        assert_eq!(driver.glass_spec(), PanelGlassSpec::default());

        let mut glass_snap = opaque_snap;
        glass_snap.theme.tokens.transparency.surface_opacity = 0.50;
        glass_snap.theme.tokens.transparency.frosted_glass = true;
        glass_snap.theme.tokens.transparency.backdrop_blur = 14.0;
        glass_snap.theme.tokens.typography.sans = "Ubuntu".to_owned();
        glass_snap.theme.revision = 2;
        let glass_look = KylverLook::from_tokens(&glass_snap.theme.tokens);
        assert!(
            resolve_tooltip_palette(&glass_look).bg.a < 0.60,
            "translucent theme must yield translucent tooltip background"
        );

        let glass_ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::new(glass_snap),
            None,
            (180.0, 30.0),
            1.0,
            true,
        );
        driver.on_context(&glass_ctx);
        let meta = driver
            .step_frame(0.0, &dispatcher)
            .expect("step tooltip glass")
            .expect("commit tooltip glass");
        assert_eq!(
            meta.glass,
            PanelGlassSpec {
                blur_px: 14,
                opacity_u8: 128,
            }
        );
        let (sans, _) = driver
            .cpu_runtime()
            .runtime()
            .state
            .component
            .font_families(&glass_ctx)
            .expect("TooltipSurface font_families");
        assert!(sans.contains("Ubuntu"));
    }

    #[test]
    fn tooltip_surface_blur_rect_tracks_visible_pill_and_clears_when_idle() {
        let mgr = Arc::new(TooltipManager::new());
        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let dispatcher = ShellDispatcher::noop();

        let idle_ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (180.0, 30.0),
            1.0,
            false,
        );
        let mut driver = ComponentPanelDriver::new(
            Box::new(TooltipSurface::new(Arc::clone(&mgr))),
            idle_ctx.clone(),
            dispatcher.clone(),
        )
        .expect("mount tooltip");
        assert_eq!(driver.blur_rect(), None);

        activate_launcher_tooltip(&mgr);
        let active_rect = mgr.active_rect().expect("active tooltip rect");
        let active_ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (active_rect.width, active_rect.height),
            1.0,
            true,
        );
        driver.set_viewport((active_rect.width, active_rect.height), 1.0);
        driver.set_visible(true);
        driver.on_context(&active_ctx);
        let _ = driver
            .step_frame(0.0, &dispatcher)
            .expect("step active tooltip");

        let blur = driver
            .blur_rect()
            .expect("visible tooltip must emit bounded blur_rect");
        assert_eq!(blur.x, 0);
        assert_eq!(blur.y, 0);
        assert_eq!(blur.width, active_rect.width.round() as u32);
        assert_eq!(blur.height, active_rect.height.round() as u32);
        assert!(blur.corner_radius_px > 0);

        driver.set_visible(false);
        driver.on_context(&idle_ctx);
        assert_eq!(driver.blur_rect(), None);

        // Re-show with a different logical size before step_frame must emit the new bounds
        // rather than stale Rune element layout from the previous tooltip.
        let resized = (active_rect.width + 64.0, active_rect.height + 6.0);
        let resized_ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::clone(&snap),
            None,
            resized,
            1.0,
            true,
        );
        driver.set_viewport(resized, 1.0);
        driver.set_visible(true);
        driver.on_context(&resized_ctx);
        let reshown_blur = driver
            .blur_rect()
            .expect("re-shown tooltip must emit bounds from ctx.logical_size before step_frame");
        assert_eq!(reshown_blur.x, 0);
        assert_eq!(reshown_blur.y, 0);
        assert_eq!(reshown_blur.width, resized.0.round() as u32);
        assert_eq!(reshown_blur.height, resized.1.round() as u32);
    }
}
