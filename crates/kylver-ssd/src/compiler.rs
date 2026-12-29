// SPDX-License-Identifier: MIT

use std::f32::consts::TAU;

use kylver_core::{
    BorderPlacement, GlowPlacement, GradientKind, MAX_DECORATION_GRADIENT_STOPS,
    PLASMA_EFFECT_MARK_BASE,
};
use rune::Color;
use rune::render::{
    Instance, KIND_DASHED, KIND_EFFECT, KIND_GRADIENT, KIND_INSET, KIND_RECT, KIND_SHADOW, NO_CLIP,
};

use crate::resolve::{
    BleedInsets, ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedShadowLayer,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DecorationPass {
    Underlay,
    Overlay,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GradientRingEffect {
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub widths: [f32; 4],
    pub kind: GradientKind,
    pub angle_rad: f32,
    pub stop_count: u32,
    pub stops: [(f32, [f32; 4]); MAX_DECORATION_GRADIENT_STOPS],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BorderFxKind {
    #[default]
    PlasmaLightning,
    Fire,
    LiquidMetal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlasmaBorderEffect {
    pub kind: BorderFxKind,
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub color: [f32; 4],
    pub thickness: f32,
    pub opacity: f32,
    pub intensity: f32,
    pub time: f32,
    pub is_light: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderMode {
    NineSlice {
        patch_width: u32,
        patch_height: u32,
        slice_left: u32,
        slice_top: u32,
        slice_right: u32,
        slice_bottom: u32,
        bleed: BleedInsets,
        cache_key: u64,
    },
    FullFrame {
        width: u32,
        height: u32,
        bleed: BleedInsets,
        cache_key: u64,
    },
}

impl RenderMode {
    #[must_use]
    pub const fn target_size(self) -> (u32, u32) {
        match self {
            Self::NineSlice {
                patch_width,
                patch_height,
                ..
            } => (patch_width, patch_height),
            Self::FullFrame { width, height, .. } => (width, height),
        }
    }

    #[must_use]
    pub const fn bleed(self) -> BleedInsets {
        match self {
            Self::NineSlice { bleed, .. } | Self::FullFrame { bleed, .. } => bleed,
        }
    }

    #[must_use]
    pub const fn cache_key(self) -> u64 {
        match self {
            Self::NineSlice { cache_key, .. } | Self::FullFrame { cache_key, .. } => cache_key,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledPass {
    pub pass: DecorationPass,
    pub mode: RenderMode,
    pub instances: Vec<Instance>,
    pub gradient_effects: Vec<GradientRingEffect>,
    pub plasma_effects: Vec<PlasmaBorderEffect>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrushedMetalBorderEffect {
    pub outset: [f32; 4],
    pub radii: [f32; 4],
    pub widths: [f32; 4],
    pub color: [f32; 4],
    pub opacity: f32,
    pub intensity: f32,
    pub is_light: bool,
}

#[derive(Debug, Clone)]
pub struct CompiledWindowDecoration {
    pub client_radii: [f32; 4],
    pub continuous_corners: bool,
    pub underlay: Option<CompiledPass>,
    pub overlay: Option<CompiledPass>,
    pub brushed_metal_border: Option<BrushedMetalBorderEffect>,
}

impl CompiledWindowDecoration {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            client_radii: [0.0; 4],
            continuous_corners: false,
            underlay: None,
            overlay: None,
            brushed_metal_border: None,
        }
    }
}

#[must_use]
pub fn compile_window_decoration(
    resolved: &ResolvedDecoration,
    window_w: u32,
    window_h: u32,
    elapsed_secs: f32,
    animations_enabled: bool,
) -> CompiledWindowDecoration {
    let size = WindowSize {
        width: window_w,
        height: window_h,
    };
    if !resolved.enabled || size.is_empty() {
        return CompiledWindowDecoration::empty();
    }
    let time = if animations_enabled {
        elapsed_secs
    } else {
        0.0
    };
    let half_min = (window_w.min(window_h) as f32) * 0.5;
    let client_radii = resolved.radii.map(|r| r.clamp(0.0, half_min));

    let frame = Frame {
        resolved,
        size,
        client_radii,
        time,
    };
    CompiledWindowDecoration {
        client_radii,
        continuous_corners: resolved.continuous_corners,
        underlay: resolved.has_underlay().then(|| frame.underlay()),
        overlay: resolved.has_overlay().then(|| frame.overlay()),
        brushed_metal_border: frame.brushed_metal_border(),
    }
}

struct WindowSize {
    width: u32,
    height: u32,
}

impl WindowSize {
    fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    fn fits_patch(&self, span: u32) -> bool {
        self.width >= span && self.height >= span
    }

    fn target(&self, bleed: BleedInsets, margin: Option<u32>) -> (RenderMode, [f32; 4]) {
        // A canonical patch has a four-pixel straight span between corners.
        let patch = margin
            .map(|m| (m, m * 2 + 4))
            .filter(|&(_, span)| self.fits_patch(span));
        let (w, h) = patch.map_or((self.width, self.height), |(_, span)| (span, span));
        let width = (w + bleed.left + bleed.right).max(1);
        let height = (h + bleed.top + bleed.bottom).max(1);
        let mode = if let Some((m, _)) = patch {
            RenderMode::NineSlice {
                patch_width: width,
                patch_height: height,
                slice_left: bleed.left + m,
                slice_top: bleed.top + m,
                slice_right: bleed.right + m,
                slice_bottom: bleed.bottom + m,
                bleed,
                cache_key: 0,
            }
        } else {
            RenderMode::FullFrame {
                width,
                height,
                bleed,
                cache_key: 0,
            }
        };
        (
            mode,
            [bleed.left as f32, bleed.top as f32, w as f32, h as f32],
        )
    }
}

struct Frame<'a> {
    resolved: &'a ResolvedDecoration,
    size: WindowSize,
    client_radii: [f32; 4],
    time: f32,
}

impl Frame<'_> {
    fn underlay_margin(&self) -> Option<u32> {
        let resolved = self.resolved;
        let max_r = max_radius(self.client_radii);

        // Minimum interior corner reach where the 2D corner Gaussian + rounded corner live.
        let mut corner_in = max_r.ceil() as u32;
        for s in &resolved.shadows {
            if s.opacity > 1e-4 {
                let reach =
                    (s.blur * 1.5 + s.spread.abs() + s.x.abs().max(s.y.abs())).ceil() as u32;
                corner_in = corner_in.max(max_r.ceil() as u32 + reach.min(48));
            }
        }
        for g in self.glows(GlowPlacement::Outer) {
            let reach = (g.blur * 1.5 + g.spread.abs() + g.x.abs().max(g.y.abs())).ceil() as u32;
            corner_in = corner_in.max(max_r.ceil() as u32 + reach.min(48));
        }
        let inner_margin = corner_in.clamp(2, 64);

        let has_underlay_fx = resolved.visible_underlay_borders().next().is_some();
        let all_punch_out = resolved
            .shadows
            .iter()
            .all(|s| s.opacity <= 1e-4 || s.punch_out);
        (all_punch_out && !has_underlay_fx).then_some(inner_margin)
    }

    fn overlay_margin(&self) -> Option<u32> {
        let resolved = self.resolved;
        let max_r = max_radius(self.client_radii);

        let all_solid_undashed = resolved
            .visible_overlay_borders()
            .all(|b| matches!(b.paint, ResolvedBorderPaint::Solid(_)) && b.dash.is_none());

        let mut inner_margin = max_r.ceil() as u32 + 2;
        for b in resolved.visible_overlay_borders() {
            let inset_reach = (b.max_width() + b.inset.max(0.0)).ceil() as u32;
            inner_margin = inner_margin.max(max_r.ceil() as u32 + inset_reach + 2);
        }
        for g in self.glows(GlowPlacement::Inner) {
            let reach = (g.blur * 1.5 + g.spread.max(0.0) + g.x.abs().max(g.y.abs())).ceil() as u32;
            inner_margin = inner_margin.max(max_r.ceil() as u32 + reach.min(48) + 2);
        }

        all_solid_undashed.then_some(inner_margin.clamp(4, 64))
    }

    fn glows(&self, placement: GlowPlacement) -> impl Iterator<Item = &ResolvedGlowLayer> {
        self.resolved
            .glows
            .iter()
            .filter(move |g| g.placement == placement && g.opacity > 1e-4)
    }

    fn animated_glows(
        &self,
        placement: GlowPlacement,
    ) -> impl Iterator<Item = (&ResolvedGlowLayer, f32)> {
        self.glows(placement).filter_map(|g| {
            let opacity = effective_glow_opacity(g, self.time);
            (opacity > 1e-4).then_some((g, opacity))
        })
    }

    fn underlay(&self) -> CompiledPass {
        let resolved = self.resolved;
        let (mode, rect) = self
            .size
            .target(resolved.underlay_bleed(), self.underlay_margin());
        let shape = WindowShape {
            rect,
            client_radii: self.client_radii,
            continuous: resolved.continuous_corners,
        };
        let mut instances = Vec::with_capacity(
            resolved.shadows.len() + resolved.glows.len() + resolved.borders.len(),
        );
        let mut effects = PassEffects::default();
        // Emit shadows back-to-front so layer 0 (contact shadow / hard accent lip) paints on top
        // of deeper cast shadows, matching CSS box-shadow ordering. Outer glows sit above shadows.
        for shadow in resolved.shadows.iter().rev().filter(|s| s.opacity > 1e-4) {
            shape.push_shadow(&mut instances, shadow);
        }
        for (glow, eff_opacity) in self.animated_glows(GlowPlacement::Outer) {
            let as_shadow = ResolvedShadowLayer {
                x: glow.x,
                y: glow.y,
                blur: glow.blur,
                spread: glow.spread,
                color: glow.color,
                opacity: eff_opacity,
                punch_out: true,
            };
            shape.push_shadow(&mut instances, &as_shadow);
        }
        for border in resolved.visible_underlay_borders() {
            instances.push(shape.ring(border).instance(
                self.time,
                &mut effects.gradients,
                &mut effects.plasma,
            ));
        }
        CompiledPass::finish(DecorationPass::Underlay, mode, instances, effects)
    }

    fn overlay(&self) -> CompiledPass {
        let resolved = self.resolved;
        let (mode, rect) = self
            .size
            .target(resolved.overlay_bleed(), self.overlay_margin());
        let shape = WindowShape {
            rect,
            client_radii: self.client_radii,
            continuous: resolved.continuous_corners,
        };
        let mut instances = Vec::with_capacity(resolved.borders.len() + resolved.glows.len());
        let mut effects = PassEffects::default();
        // Borders cover the inner rim glow.
        for (glow, opacity) in self.animated_glows(GlowPlacement::Inner) {
            shape.push_inset_glow(&mut instances, glow, opacity);
        }
        for border in resolved.visible_overlay_borders() {
            instances.push(shape.ring(border).instance(
                self.time,
                &mut effects.gradients,
                &mut effects.plasma,
            ));
        }
        CompiledPass::finish(DecorationPass::Overlay, mode, instances, effects)
    }

    fn brushed_metal_border(&self) -> Option<BrushedMetalBorderEffect> {
        let border = self.resolved.visible_brushed_metal_borders().next()?;
        let ResolvedBorderPaint::BrushedMetal {
            color,
            intensity,
            is_light,
        } = border.paint
        else {
            return None;
        };
        let widths = border.effective_widths();
        let [t, r, b, l] = widths;
        let factor = match border.placement {
            BorderPlacement::Outside => 1.0,
            BorderPlacement::Center => 0.5,
            BorderPlacement::Inside => 0.0,
        };
        let ex_l = l * factor - border.inset;
        let ex_t = t * factor - border.inset;
        let ex_r = r * factor - border.inset;
        let ex_b = b * factor - border.inset;
        let outer_radii = [
            grow_corner_radius(self.client_radii[0], ex_t.max(ex_l)),
            grow_corner_radius(self.client_radii[1], ex_t.max(ex_r)),
            grow_corner_radius(self.client_radii[2], ex_b.max(ex_r)),
            grow_corner_radius(self.client_radii[3], ex_b.max(ex_l)),
        ];
        Some(BrushedMetalBorderEffect {
            outset: [ex_l, ex_t, ex_r, ex_b],
            radii: signed_corner_radii(outer_radii, self.resolved.continuous_corners),
            widths,
            color: [color.r, color.g, color.b, color.a],
            opacity: border.opacity.clamp(0.0, 1.0),
            intensity,
            is_light,
        })
    }
}

#[derive(Default)]
struct PassEffects {
    gradients: Vec<GradientRingEffect>,
    plasma: Vec<PlasmaBorderEffect>,
}

impl CompiledPass {
    fn finish(
        pass: DecorationPass,
        mode: RenderMode,
        instances: Vec<Instance>,
        effects: PassEffects,
    ) -> Self {
        let key = hash_compiled_pass(pass, mode, &instances, &effects);
        Self {
            pass,
            mode: with_cache_key(mode, key),
            instances,
            gradient_effects: effects.gradients,
            plasma_effects: effects.plasma,
        }
    }
}

struct WindowShape {
    rect: [f32; 4],
    client_radii: [f32; 4],
    continuous: bool,
}

impl WindowShape {
    fn push_shadow(&self, out: &mut Vec<Instance>, shadow: &ResolvedShadowLayer) {
        let Self {
            rect: win_rect,
            client_radii,
            continuous,
        } = *self;
        let [x, y, w, h] = win_rect;
        let sp = shadow.spread;
        let dx = shadow.x - sp;
        let dy = shadow.y - sp;
        let rect = [x + dx, y + dy, w + 2.0 * sp, h + 2.0 * sp];
        if rect[2] <= 0.0 || rect[3] <= 0.0 {
            return;
        }

        let sradii = client_radii.map(|r| if r > 0.0 { (r + sp).max(0.0) } else { 0.0 });
        let fill = shadow.color.premul_srgb(shadow.opacity);
        let sigma = (shadow.blur * 0.5).max(0.5);

        let (radii, uv) = if shadow.punch_out {
            let avg_hole_r = max_radius(client_radii);
            let hole_r = if continuous && avg_hole_r > 0.0 {
                -avg_hole_r
            } else {
                avg_hole_r
            };
            ([sradii[0], sradii[1], sradii[2], hole_r], [-dx, -dy, w, h])
        } else {
            (sradii, [0.0; 4])
        };

        out.push(Instance {
            rect,
            radii,
            fill,
            border: [0.0; 4],
            params: [0.0, KIND_SHADOW, sigma, 1.0],
            uv,
            clip: NO_CLIP,
            fade: [0; 4],
        });
    }

    fn push_inset_glow(&self, out: &mut Vec<Instance>, glow: &ResolvedGlowLayer, eff_opacity: f32) {
        let Self {
            rect: win_rect,
            client_radii,
            continuous,
        } = *self;
        let signed_radii = signed_corner_radii(client_radii, continuous);
        let fill = glow.color.premul_srgb(eff_opacity);
        let sigma = if glow.blur > 0.0 {
            (glow.blur * 0.5).max(0.5)
        } else {
            0.0
        };
        out.push(Instance {
            rect: win_rect,
            radii: signed_radii,
            fill,
            border: [0.0; 4],
            params: [glow.spread, KIND_INSET, sigma, 1.0],
            uv: [glow.x, glow.y, 0.0, 0.0],
            clip: NO_CLIP,
            fade: [0; 4],
        });
    }

    fn ring<'a>(&self, border: &'a ResolvedBorderLayer) -> BorderRing<'a> {
        let Self {
            rect: win_rect,
            client_radii,
            continuous,
        } = *self;
        let [x, y, w, h] = win_rect;
        let widths = border.effective_widths();
        let [t, r, b, l] = widths;
        let max_width = widths.into_iter().fold(0.0_f32, f32::max);
        let factor = match border.placement {
            BorderPlacement::Outside => 1.0,
            BorderPlacement::Center => 0.5,
            BorderPlacement::Inside => 0.0,
        };
        let ex_l = l * factor - border.inset;
        let ex_t = t * factor - border.inset;
        let ex_r = r * factor - border.inset;
        let ex_b = b * factor - border.inset;

        let rect = [
            x - ex_l,
            y - ex_t,
            (w + ex_l + ex_r).max(1.0),
            (h + ex_t + ex_b).max(1.0),
        ];

        // Concentric outer corner radii matching the expanded border box cleanly.
        let outer_radii = [
            grow_corner_radius(client_radii[0], ex_t.max(ex_l)),
            grow_corner_radius(client_radii[1], ex_t.max(ex_r)),
            grow_corner_radius(client_radii[2], ex_b.max(ex_r)),
            grow_corner_radius(client_radii[3], ex_b.max(ex_l)),
        ];
        let signed_radii = signed_corner_radii(outer_radii, continuous);
        BorderRing {
            border,
            rect,
            window_rect: win_rect,
            window_radii: client_radii,
            radii: signed_radii,
            max_width,
        }
    }
}

struct BorderRing<'a> {
    border: &'a ResolvedBorderLayer,
    rect: [f32; 4],
    window_rect: [f32; 4],
    window_radii: [f32; 4],
    radii: [f32; 4],
    max_width: f32,
}

impl BorderRing<'_> {
    fn dashed(&self, dash: kylver_core::BorderDashSpec, time: f32) -> Instance {
        let border = self.border;
        let (top_c, bot_c) = match &border.paint {
            ResolvedBorderPaint::Solid(c) => {
                let p = c.premul_srgb(border.opacity);
                (p, p)
            }
            ResolvedBorderPaint::PlasmaLightning { color, .. }
            | ResolvedBorderPaint::Fire { color, .. }
            | ResolvedBorderPaint::LiquidMetal { color, .. }
            | ResolvedBorderPaint::BrushedMetal { color, .. } => {
                let p = color.premul_srgb(border.opacity);
                (p, p)
            }
            ResolvedBorderPaint::Gradient { stops, .. } => {
                let first = stops
                    .first()
                    .map_or(Color::WHITE, |s| s.color)
                    .premul_srgb(border.opacity);
                let last = stops
                    .last()
                    .map_or(Color::WHITE, |s| s.color)
                    .premul_srgb(border.opacity);
                (first, last)
            }
        };
        let period = (dash.dash + dash.gap).max(2.0);
        let phase = (dash.phase + dash.speed * time).rem_euclid(period);
        Instance {
            rect: self.rect,
            radii: self.radii,
            fill: top_c,
            border: bot_c,
            params: [self.max_width, KIND_DASHED, 0.5, 1.0],
            uv: [dash.dash, dash.gap, phase, 0.0],
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }

    fn instance(
        &self,
        time: f32,
        gradient_effects: &mut Vec<GradientRingEffect>,
        plasma_effects: &mut Vec<PlasmaBorderEffect>,
    ) -> Instance {
        let border = self.border;
        if let Some(dash) = border.dash {
            return self.dashed(dash, time);
        }
        if let Some((kind, color, intensity, speed, is_light)) = Self::fx_params(&border.paint) {
            return self.fx_marker(
                kind,
                (color, intensity, time * speed, is_light),
                plasma_effects,
            );
        }
        match &border.paint {
            ResolvedBorderPaint::Solid(color) => self.solid_instance(*color),
            ResolvedBorderPaint::Gradient {
                kind,
                angle_deg,
                speed_deg_per_sec,
                stops,
            } => {
                let eff_deg = (*angle_deg + *speed_deg_per_sec * time).rem_euclid(360.0);
                if let Some(colors) = self.vertical_colors(*kind, stops, eff_deg) {
                    self.vertical(colors)
                } else {
                    let effect = self.effect(*kind, stops, eff_deg);
                    let index = gradient_effects.len() as u32;
                    gradient_effects.push(effect);
                    self.marker(index)
                }
            }
            ResolvedBorderPaint::BrushedMetal { color, .. } => self.solid_instance(*color),
            ResolvedBorderPaint::PlasmaLightning { .. }
            | ResolvedBorderPaint::Fire { .. }
            | ResolvedBorderPaint::LiquidMetal { .. } => unreachable!("handled above"),
        }
    }

    fn solid_instance(&self, color: Color) -> Instance {
        let border = self.border;
        let edge = color.premul_srgb(border.opacity);
        let uv = if border.is_uniform_width() {
            [0.0; 4]
        } else {
            border.widths
        };
        Instance {
            rect: self.rect,
            radii: self.radii,
            fill: [0.0; 4],
            border: edge,
            params: [self.max_width, KIND_RECT, 0.5, border.opacity.max(1e-4)],
            uv,
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }

    fn fx_params(paint: &ResolvedBorderPaint) -> Option<(BorderFxKind, Color, f32, f32, bool)> {
        match *paint {
            ResolvedBorderPaint::PlasmaLightning {
                color,
                intensity,
                speed,
                is_light,
            } => Some((
                BorderFxKind::PlasmaLightning,
                color,
                intensity,
                speed,
                is_light,
            )),
            ResolvedBorderPaint::Fire {
                color,
                intensity,
                speed,
                is_light,
            } => Some((BorderFxKind::Fire, color, intensity, speed, is_light)),
            ResolvedBorderPaint::LiquidMetal {
                color,
                intensity,
                speed,
                is_light,
            } => Some((BorderFxKind::LiquidMetal, color, intensity, speed, is_light)),
            ResolvedBorderPaint::Solid(_)
            | ResolvedBorderPaint::Gradient { .. }
            | ResolvedBorderPaint::BrushedMetal { .. } => None,
        }
    }

    fn fx_marker(
        &self,
        kind: BorderFxKind,
        (color, intensity, time, is_light): (Color, f32, f32, bool),
        plasma_effects: &mut Vec<PlasmaBorderEffect>,
    ) -> Instance {
        let index = plasma_effects.len() as u32;
        let (rect, radii) = if kind == BorderFxKind::LiquidMetal {
            (self.rect, self.radii.map(f32::abs))
        } else {
            (self.window_rect, self.window_radii)
        };
        plasma_effects.push(PlasmaBorderEffect {
            kind,
            rect,
            radii,
            color: [color.r, color.g, color.b, color.a],
            thickness: self.max_width,
            opacity: self.border.opacity,
            intensity,
            time,
            is_light,
        });
        self.marker(PLASMA_EFFECT_MARK_BASE + index)
    }

    fn vertical_colors(
        &self,
        kind: GradientKind,
        stops: &[crate::ResolvedGradientStop],
        eff_deg: f32,
    ) -> Option<(Color, Color)> {
        if kind != GradientKind::Linear || stops.len() != 2 {
            return None;
        }
        if !self.border.is_uniform_width() {
            return None;
        }
        if (eff_deg - 90.0).abs() < 0.25 {
            Some((stops[0].color, stops[1].color))
        } else if (eff_deg - 270.0).abs() < 0.25 {
            Some((stops[1].color, stops[0].color))
        } else {
            None
        }
    }

    fn vertical(&self, (top_c, bot_c): (Color, Color)) -> Instance {
        let border = self.border;
        Instance {
            rect: self.rect,
            radii: self.radii,
            fill: [0.0; 4],
            border: top_c.premul_srgb(border.opacity),
            params: [self.max_width, KIND_GRADIENT, 0.5, border.opacity.max(1e-4)],
            uv: bot_c.premul_srgb(border.opacity),
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }

    fn effect(
        &self,
        kind: GradientKind,
        stops: &[crate::ResolvedGradientStop],
        eff_deg: f32,
    ) -> GradientRingEffect {
        let border = self.border;
        let mut packed_stops = [(0.0_f32, [0.0_f32; 4]); MAX_DECORATION_GRADIENT_STOPS];
        let count = stops.len().min(MAX_DECORATION_GRADIENT_STOPS);
        for (dst, src) in packed_stops.iter_mut().zip(stops.iter().take(count)) {
            *dst = (src.pos, src.color.premul_srgb(border.opacity));
        }
        GradientRingEffect {
            rect: self.rect,
            radii: self.radii,
            widths: border.widths,
            kind,
            angle_rad: eff_deg.to_radians(),
            stop_count: count as u32,
            stops: packed_stops,
        }
    }

    // Rune carries the inline effect index as two exactly representable 16-bit halves.
    fn marker(&self, effect_idx: u32) -> Instance {
        let mark_lo = (effect_idx & 0xffff) as f32;
        let mark_hi = ((effect_idx >> 16) & 0xffff) as f32;
        Instance {
            rect: self.rect,
            radii: self.radii,
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [mark_lo, mark_hi, 0.0, 0.0],
            params: [0.0, KIND_EFFECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }
}

fn effective_glow_opacity(glow: &ResolvedGlowLayer, time: f32) -> f32 {
    if let Some(pulse) = glow.pulse {
        let phase = (time / pulse.period_secs.max(0.2)) * TAU;
        let wave = 0.5 - 0.5 * phase.cos();
        (pulse.min_opacity + (pulse.max_opacity - pulse.min_opacity) * wave).clamp(0.0, 1.0)
    } else {
        glow.opacity
    }
}

fn grow_corner_radius(inner_r: f32, expansion: f32) -> f32 {
    if inner_r > 0.0 {
        (inner_r + expansion).max(0.0)
    } else if expansion > 0.0 {
        // Keep sharp inner corners sharp on outside borders unless corner radius > 0.
        0.0
    } else {
        0.0
    }
}

fn signed_corner_radii(radii: [f32; 4], continuous: bool) -> [f32; 4] {
    if continuous {
        radii.map(|r| if r > 0.0 { -r } else { 0.0 })
    } else {
        radii
    }
}

fn max_radius(radii: [f32; 4]) -> f32 {
    radii[0].max(radii[1]).max(radii[2]).max(radii[3]).max(0.0)
}

const fn with_cache_key(mode: RenderMode, cache_key: u64) -> RenderMode {
    match mode {
        RenderMode::NineSlice {
            patch_width,
            patch_height,
            slice_left,
            slice_top,
            slice_right,
            slice_bottom,
            bleed,
            ..
        } => RenderMode::NineSlice {
            patch_width,
            patch_height,
            slice_left,
            slice_top,
            slice_right,
            slice_bottom,
            bleed,
            cache_key,
        },
        RenderMode::FullFrame {
            width,
            height,
            bleed,
            ..
        } => RenderMode::FullFrame {
            width,
            height,
            bleed,
            cache_key,
        },
    }
}

fn hash_compiled_pass(
    pass: DecorationPass,
    mode: RenderMode,
    instances: &[Instance],
    effects: &PassEffects,
) -> u64 {
    let mut hash = PassHash(0xcbf2_9ce4_8422_2325);
    hash.word(pass as u32);
    let (tw, th) = mode.target_size();
    hash.word(tw);
    hash.word(th);
    hash.word(match mode {
        RenderMode::NineSlice { .. } => 1,
        RenderMode::FullFrame { .. } => 2,
    });
    hash.bytes(bytemuck::cast_slice(instances));
    for effect in &effects.gradients {
        hash.effect(effect);
    }
    for plasma in &effects.plasma {
        hash.plasma_effect(plasma);
    }
    hash.0
}

// FNV-1a over raw instance bytes and little-endian, zero-normalized effect fields.
struct PassHash(u64);

impl PassHash {
    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn word(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }

    fn float(&mut self, v: f32) {
        self.word(if v == 0.0 { 0 } else { v.to_bits() });
    }

    fn vector(&mut self, values: [f32; 4]) {
        for v in values {
            self.float(v);
        }
    }

    fn effect(&mut self, eff: &GradientRingEffect) {
        self.vector(eff.rect);
        self.vector(eff.radii);
        self.vector(eff.widths);
        self.word(eff.kind as u32);
        self.float(eff.angle_rad);
        self.word(eff.stop_count);
        for (pos, rgba) in eff.stops.iter().take(eff.stop_count as usize) {
            self.float(*pos);
            self.vector(*rgba);
        }
    }

    fn plasma_effect(&mut self, eff: &PlasmaBorderEffect) {
        self.word(eff.kind as u32);
        self.vector(eff.rect);
        self.vector(eff.radii);
        self.vector(eff.color);
        self.float(eff.thickness);
        self.float(eff.opacity);
        self.float(eff.intensity);
        self.float(eff.time);
        self.word(u32::from(eff.is_light));
    }
}
