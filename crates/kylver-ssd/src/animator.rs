// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_core::{SpringScalar, WindowDecorationContext, WindowId};
use rune::Color;

use crate::resolve::{
    ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedGradientStop, ResolvedShadowLayer,
};

const PROGRESS_EPS: f32 = 0.002;
const VELOCITY_EPS: f32 = 0.01;
const FOCUS_FADE_SECS: f32 = 0.090;

fn omega_from_stiffness(stiffness: f32) -> f32 {
    if stiffness.is_finite() && stiffness > 0.0 {
        stiffness.sqrt().clamp(4.0, 80.0)
    } else {
        20.5
    }
}

struct WindowStepOutcome {
    still_moving: bool,
    changed: bool,
}

pub(crate) struct StepOutcome {
    pub animating: bool,
    pub changed: bool,
}

struct DecorationSpring {
    from: ResolvedDecoration,
    progress: SpringScalar,
    omega: f32,
}

struct FocusFade {
    from: Vec<ResolvedGlowLayer>,
    elapsed: f32,
}

struct WindowAnimState {
    target: ResolvedDecoration,
    last_resolved: ResolvedDecoration,
    spring: Option<DecorationSpring>,
    fade: Option<FocusFade>,
    focus: Option<bool>,
    visible: bool,
}

impl WindowAnimState {
    fn new(initial: ResolvedDecoration, focus: Option<bool>) -> Self {
        Self {
            target: initial.clone(),
            last_resolved: initial,
            spring: None,
            fade: None,
            focus,
            visible: true,
        }
    }

    fn is_continuously_animated(&self) -> bool {
        self.visible && self.last_resolved.has_continuous_animation()
    }

    fn set_target(
        &mut self,
        next: ResolvedDecoration,
        animations_enabled: bool,
        focus: Option<bool>,
    ) -> bool {
        let previous_focus = std::mem::replace(&mut self.focus, focus);
        let snap = !animations_enabled
            || !next.transition_enabled
            || !self.last_resolved.enabled
            || !next.enabled;

        let interrupt = snap && self.is_transitioning();
        if self.target == next && !interrupt {
            return false;
        }

        if snap {
            *self = Self::new(next, focus);
        } else {
            self.retarget(next, previous_focus);
        }
        true
    }

    fn retarget(&mut self, next: ResolvedDecoration, previous_focus: Option<bool>) {
        if previous_focus.zip(self.focus).is_some_and(|(a, b)| a != b) {
            self.switch_focus(&next);
        } else if self.target.glows != next.glows {
            self.fade = None;
        }

        // Only restart the spring if its own target changed, not on every focus reversal.
        if self.target != next {
            let mut from = self.last_resolved.clone();
            if self.fade.is_some() {
                from.glows.clone_from(&next.glows);
            }
            self.spring = (from != next).then(|| DecorationSpring {
                from,
                progress: SpringScalar::new(0.0),
                omega: omega_from_stiffness(next.spring_stiffness),
            });
            self.target = next;
        }
    }

    fn switch_focus(&mut self, next: &ResolvedDecoration) {
        self.last_resolved.borders.clone_from(&next.borders);
        self.fade = (self.last_resolved.glows != next.glows).then(|| FocusFade {
            from: self.last_resolved.glows.clone(),
            elapsed: 0.0,
        });
        // Remove focus feedback from both ends of any ongoing shadow/radius spring.
        self.target.borders.clone_from(&next.borders);
        self.target.glows.clone_from(&next.glows);
        if let Some(spring) = &mut self.spring {
            spring.from.borders.clone_from(&next.borders);
            spring.from.glows.clone_from(&next.glows);
        }
    }

    fn step_spring(&mut self, dt: f32) {
        let Some(spring) = &mut self.spring else {
            return;
        };
        if spring
            .progress
            .step(1.0, spring.omega, dt, PROGRESS_EPS, VELOCITY_EPS)
        {
            let t = spring.progress.value.clamp(0.0, 1.0);
            self.last_resolved = blend_decoration(&spring.from, &self.target, t);
        } else {
            self.last_resolved.clone_from(&self.target);
            self.spring = None;
        }
    }

    fn step_fade(&mut self, dt: f32) {
        let Some(fade) = &mut self.fade else {
            return;
        };
        fade.elapsed += dt;
        if fade.elapsed >= FOCUS_FADE_SECS {
            self.last_resolved.glows.clone_from(&self.target.glows);
            self.fade = None;
        } else {
            let t = fade.elapsed / FOCUS_FADE_SECS;
            self.last_resolved.glows = Blend(t * (2.0 - t)).glows(&fade.from, &self.target.glows);
        }
    }

    fn step(&mut self, dt_secs: f32) -> WindowStepOutcome {
        if !self.is_transitioning() || dt_secs <= 0.0 {
            return WindowStepOutcome {
                still_moving: self.is_transitioning(),
                changed: false,
            };
        }
        self.step_spring(dt_secs);
        self.step_fade(dt_secs);
        WindowStepOutcome {
            still_moving: self.is_transitioning(),
            changed: true,
        }
    }

    fn is_transitioning(&self) -> bool {
        self.spring.is_some() || self.fade.is_some()
    }
}

#[derive(Default)]
pub struct DecorationAnimator {
    windows: HashMap<WindowId, WindowAnimState>,
    elapsed_secs: f32,
    any_continuous: bool,
}

impl DecorationAnimator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn refresh_any_continuous(&mut self, animations_enabled: bool) {
        self.any_continuous = animations_enabled
            && self
                .windows
                .values()
                .any(WindowAnimState::is_continuously_animated);
    }

    pub fn set_visible_windows(
        &mut self,
        visible: &HashSet<WindowId>,
        animations_enabled: bool,
    ) -> bool {
        let prev = self.any_continuous;
        for (&id, entry) in &mut self.windows {
            entry.visible = visible.contains(&id);
        }
        self.refresh_any_continuous(animations_enabled);
        self.any_continuous != prev
    }

    pub fn prune_closed_with(&mut self, mut is_live: impl FnMut(WindowId) -> bool) -> bool {
        let before = self.windows.len();
        self.windows.retain(|&id, _| is_live(id));
        let removed = self.windows.len() != before;
        if removed && self.any_continuous {
            self.refresh_any_continuous(true);
        }
        removed
    }

    pub fn prune_closed(&mut self, live: &HashSet<WindowId>) -> bool {
        self.prune_closed_with(|id| live.contains(&id))
    }

    pub fn set_target(
        &mut self,
        window_id: WindowId,
        target: ResolvedDecoration,
        animations_enabled: bool,
    ) -> bool {
        self.update_target((window_id, None), target, animations_enabled)
    }

    pub(crate) fn set_window_target(
        &mut self,
        ctx: &WindowDecorationContext<'_>,
        target: ResolvedDecoration,
        animations_enabled: bool,
    ) -> bool {
        // Overview, grab, moving and drop indicators have their own spring transition rules.
        let focus = (!ctx.in_overview && !ctx.grabbed && !ctx.moving && !ctx.drop_target)
            .then_some(ctx.focused);
        self.update_target((ctx.window_id, focus), target, animations_enabled)
    }

    fn update_target(
        &mut self,
        (window_id, focus): (WindowId, Option<bool>),
        target: ResolvedDecoration,
        animations_enabled: bool,
    ) -> bool {
        let prev_any_continuous = self.any_continuous;
        let changed = if let Some(entry) = self.windows.get_mut(&window_id) {
            entry.visible = true;
            entry.set_target(target, animations_enabled, focus)
        } else {
            self.windows
                .insert(window_id, WindowAnimState::new(target, focus));
            true
        };
        self.refresh_any_continuous(animations_enabled);
        changed || self.any_continuous != prev_any_continuous
    }

    pub(crate) fn step_with_change(
        &mut self,
        dt_secs: f32,
        animations_enabled: bool,
    ) -> StepOutcome {
        let dt = if dt_secs.is_finite() && dt_secs > 0.0 {
            dt_secs.min(0.1)
        } else {
            0.0
        };

        let prev_any_continuous = self.any_continuous;
        let mut any_transition = false;
        let mut any_continuous = false;
        let mut changed = false;
        for entry in self.windows.values_mut() {
            let outcome = entry.step(dt);
            any_transition |= outcome.still_moving;
            changed |= outcome.changed;
            any_continuous |= animations_enabled && entry.is_continuously_animated();
        }
        self.any_continuous = any_continuous;
        changed |= any_continuous != prev_any_continuous;
        if any_continuous && dt > 0.0 {
            self.elapsed_secs = (self.elapsed_secs + dt).rem_euclid(3600.0);
            changed = true;
        }
        StepOutcome {
            animating: any_transition || any_continuous,
            changed,
        }
    }

    pub fn step(&mut self, dt_secs: f32, animations_enabled: bool) -> bool {
        self.step_with_change(dt_secs, animations_enabled).animating
    }

    #[must_use]
    pub fn current(&self, window_id: WindowId) -> Option<&ResolvedDecoration> {
        self.windows.get(&window_id).map(|w| &w.last_resolved)
    }

    #[must_use]
    pub const fn elapsed_secs(&self) -> f32 {
        self.elapsed_secs
    }

    #[must_use]
    pub fn is_window_transitioning(&self, window_id: WindowId, animations_enabled: bool) -> bool {
        self.windows.get(&window_id).is_some_and(|entry| {
            entry.is_transitioning()
                || (animations_enabled && entry.last_resolved.has_continuous_animation())
        })
    }

    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.any_continuous || self.windows.values().any(WindowAnimState::is_transitioning)
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn srgb_to_linear(c: f32) -> f32 {
    let v = c.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let v = c.clamp(0.0, 1.0);
    if v >= 1.0 {
        return 1.0;
    }
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        (1.055 * v.powf(1.0 / 2.4) - 0.055).clamp(0.0, 1.0)
    }
}

fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    if t <= 0.0 || a == b {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let aa = a.a.clamp(0.0, 1.0);
    let ba = b.a.clamp(0.0, 1.0);
    let out_a = lerp(aa, ba, t).clamp(0.0, 1.0);
    if out_a <= 1e-6 {
        return Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
    }
    let pr = lerp(srgb_to_linear(a.r) * aa, srgb_to_linear(b.r) * ba, t);
    let pg = lerp(srgb_to_linear(a.g) * aa, srgb_to_linear(b.g) * ba, t);
    let pb = lerp(srgb_to_linear(a.b) * aa, srgb_to_linear(b.b) * ba, t);
    Color {
        r: linear_to_srgb(pr / out_a),
        g: linear_to_srgb(pg / out_a),
        b: linear_to_srgb(pb / out_a),
        a: out_a,
    }
}

#[derive(Clone, Copy)]
struct ColorOpacity {
    color: Color,
    opacity: f32,
}

fn lerp_color_with_opacity(a: ColorOpacity, b: ColorOpacity, t: f32) -> ColorOpacity {
    let out_opacity = lerp(a.opacity, b.opacity, t).clamp(0.0, 1.0);
    if t <= 0.0 {
        return ColorOpacity {
            color: a.color,
            opacity: a.opacity.clamp(0.0, 1.0),
        };
    }
    if t >= 1.0 {
        return ColorOpacity {
            color: b.color,
            opacity: b.opacity.clamp(0.0, 1.0),
        };
    }
    if a.color == b.color {
        return ColorOpacity {
            color: a.color,
            opacity: out_opacity,
        };
    }
    let wa = (a.color.a * a.opacity).clamp(0.0, 1.0);
    let wb = (b.color.a * b.opacity).clamp(0.0, 1.0);
    let w_out = lerp(wa, wb, t).clamp(0.0, 1.0);
    if w_out <= 1e-6 {
        return ColorOpacity {
            color: lerp_color(a.color, b.color, t),
            opacity: out_opacity,
        };
    }
    let pr = lerp(
        srgb_to_linear(a.color.r) * wa,
        srgb_to_linear(b.color.r) * wb,
        t,
    );
    let pg = lerp(
        srgb_to_linear(a.color.g) * wa,
        srgb_to_linear(b.color.g) * wb,
        t,
    );
    let pb = lerp(
        srgb_to_linear(a.color.b) * wa,
        srgb_to_linear(b.color.b) * wb,
        t,
    );
    let out_a = lerp(a.color.a.clamp(0.0, 1.0), b.color.a.clamp(0.0, 1.0), t).clamp(0.0, 1.0);
    ColorOpacity {
        color: Color {
            r: linear_to_srgb(pr / w_out),
            g: linear_to_srgb(pg / w_out),
            b: linear_to_srgb(pb / w_out),
            a: out_a,
        },
        opacity: out_opacity,
    }
}

fn blend_decoration(a: &ResolvedDecoration, b: &ResolvedDecoration, t: f32) -> ResolvedDecoration {
    let radii = [
        lerp(a.radii[0], b.radii[0], t),
        lerp(a.radii[1], b.radii[1], t),
        lerp(a.radii[2], b.radii[2], t),
        lerp(a.radii[3], b.radii[3], t),
    ];

    let blend = Blend(t);
    let borders = blend.layers(
        (&a.borders, &b.borders),
        |x, y| blend_border(x, y, t),
        |b| &mut b.opacity,
    );
    let shadows = blend.layers(
        (&a.shadows, &b.shadows),
        |x, y| Some(blend.shadow(x, y)),
        |s| &mut s.opacity,
    );
    let glows = blend.glows(&a.glows, &b.glows);

    ResolvedDecoration {
        enabled: b.enabled,
        radii,
        continuous_corners: b.continuous_corners,
        borders,
        shadows,
        glows,
        transition_enabled: b.transition_enabled,
        spring_stiffness: b.spring_stiffness,
        spring_damping: b.spring_damping,
    }
}

#[derive(Clone, Copy)]
struct Blend(f32);

impl Blend {
    fn glows(self, from: &[ResolvedGlowLayer], to: &[ResolvedGlowLayer]) -> Vec<ResolvedGlowLayer> {
        self.layers((from, to), |x, y| self.glow(x, y), |g| &mut g.opacity)
    }

    // Pair layers by index. Incompatible pairs fade out then in, in paint order.
    fn layers<L: Clone>(
        self,
        (from, to): (&[L], &[L]),
        interpolate: impl Fn(&L, &L) -> Option<L>,
        opacity: impl Fn(&mut L) -> &mut f32,
    ) -> Vec<L> {
        let count = from.len().max(to.len());
        let mut layers = Vec::with_capacity(count);
        for i in 0..count {
            let old = from.get(i);
            let new = to.get(i);
            if let Some(layer) = old.zip(new).and_then(|(a, b)| interpolate(a, b)) {
                layers.push(layer);
                continue;
            }
            if let Some(layer) = old {
                push_faded(&mut layers, layer.clone(), 1.0 - self.0, &opacity);
            }
            if let Some(layer) = new {
                push_faded(&mut layers, layer.clone(), self.0, &opacity);
            }
        }
        layers
    }

    fn shadow(self, a: &ResolvedShadowLayer, b: &ResolvedShadowLayer) -> ResolvedShadowLayer {
        let t = self.0;
        let blended = lerp_color_with_opacity(
            ColorOpacity {
                color: a.color,
                opacity: a.opacity,
            },
            ColorOpacity {
                color: b.color,
                opacity: b.opacity,
            },
            t,
        );
        ResolvedShadowLayer {
            x: lerp(a.x, b.x, t),
            y: lerp(a.y, b.y, t),
            blur: lerp(a.blur, b.blur, t).max(0.0),
            spread: lerp(a.spread, b.spread, t),
            color: blended.color,
            opacity: blended.opacity,
            punch_out: b.punch_out,
        }
    }

    fn glow(self, a: &ResolvedGlowLayer, b: &ResolvedGlowLayer) -> Option<ResolvedGlowLayer> {
        if a.placement != b.placement {
            return None;
        }
        let t = self.0;
        let blended = lerp_color_with_opacity(
            ColorOpacity {
                color: a.color,
                opacity: a.opacity,
            },
            ColorOpacity {
                color: b.color,
                opacity: b.opacity,
            },
            t,
        );
        Some(ResolvedGlowLayer {
            placement: b.placement,
            x: lerp(a.x, b.x, t),
            y: lerp(a.y, b.y, t),
            blur: lerp(a.blur, b.blur, t).max(0.0),
            spread: lerp(a.spread, b.spread, t),
            color: blended.color,
            opacity: blended.opacity,
            pulse: b.pulse,
        })
    }
}

fn push_faded<L>(
    layers: &mut Vec<L>,
    mut layer: L,
    factor: f32,
    opacity: impl FnOnce(&mut L) -> &mut f32,
) {
    let alpha = opacity(&mut layer);
    *alpha *= factor;
    if *alpha > 1e-4 {
        layers.push(layer);
    }
}

fn blend_border(
    a: &ResolvedBorderLayer,
    b: &ResolvedBorderLayer,
    t: f32,
) -> Option<ResolvedBorderLayer> {
    if a.placement != b.placement
        || std::mem::discriminant(&a.paint) != std::mem::discriminant(&b.paint)
    {
        return None;
    }
    let widths = [
        lerp(a.widths[0], b.widths[0], t).max(0.0),
        lerp(a.widths[1], b.widths[1], t).max(0.0),
        lerp(a.widths[2], b.widths[2], t).max(0.0),
        lerp(a.widths[3], b.widths[3], t).max(0.0),
    ];
    let (paint, opacity) = blend_border_paint(a, b, t);

    Some(ResolvedBorderLayer {
        widths,
        placement: b.placement,
        inset: lerp(a.inset, b.inset, t),
        paint,
        dash: b.dash,
        opacity,
    })
}

fn blend_border_paint(
    a: &ResolvedBorderLayer,
    b: &ResolvedBorderLayer,
    t: f32,
) -> (ResolvedBorderPaint, f32) {
    let fallback_opacity = lerp(a.opacity, b.opacity, t).clamp(0.0, 1.0);
    match (&a.paint, &b.paint) {
        (ResolvedBorderPaint::Solid(ca), ResolvedBorderPaint::Solid(cb)) => {
            let blended = lerp_color_with_opacity(
                ColorOpacity {
                    color: *ca,
                    opacity: a.opacity,
                },
                ColorOpacity {
                    color: *cb,
                    opacity: b.opacity,
                },
                t,
            );
            (ResolvedBorderPaint::Solid(blended.color), blended.opacity)
        }
        (ResolvedBorderPaint::Gradient { .. }, ResolvedBorderPaint::Gradient { .. }) => {
            blend_gradient_paint(&a.paint, &b.paint, t, fallback_opacity)
        }
        (
            ResolvedBorderPaint::PlasmaLightning { .. },
            ResolvedBorderPaint::PlasmaLightning { .. },
        )
        | (ResolvedBorderPaint::Fire { .. }, ResolvedBorderPaint::Fire { .. })
        | (ResolvedBorderPaint::LiquidMetal { .. }, ResolvedBorderPaint::LiquidMetal { .. })
        | (ResolvedBorderPaint::BrushedMetal { .. }, ResolvedBorderPaint::BrushedMetal { .. }) => {
            blend_fx_paint(a, b, t)
        }
        _ => (b.paint.clone(), fallback_opacity),
    }
}

fn blend_gradient_paint(
    a: &ResolvedBorderPaint,
    b: &ResolvedBorderPaint,
    t: f32,
    opacity: f32,
) -> (ResolvedBorderPaint, f32) {
    let (
        ResolvedBorderPaint::Gradient {
            kind: ka,
            angle_deg: aa,
            stops: sa,
            ..
        },
        ResolvedBorderPaint::Gradient {
            kind: kb,
            angle_deg: ab,
            speed_deg_per_sec,
            stops: sb,
        },
    ) = (a, b)
    else {
        return (b.clone(), opacity);
    };
    if ka != kb || sa.len() != sb.len() {
        return (b.clone(), opacity);
    }
    let stops = sa
        .iter()
        .zip(sb.iter())
        .map(|(x, y)| ResolvedGradientStop {
            pos: lerp(x.pos, y.pos, t),
            color: lerp_color(x.color, y.color, t),
        })
        .collect();
    (
        ResolvedBorderPaint::Gradient {
            kind: *kb,
            angle_deg: lerp(*aa, *ab, t),
            speed_deg_per_sec: *speed_deg_per_sec,
            stops,
        },
        opacity,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FxPaintTag {
    Plasma,
    Fire,
    LiquidMetal,
    BrushedMetal,
}

fn extract_fx_fields(paint: &ResolvedBorderPaint) -> Option<(Color, f32, f32, bool, FxPaintTag)> {
    match *paint {
        ResolvedBorderPaint::PlasmaLightning {
            color,
            intensity,
            speed,
            is_light,
        } => Some((color, intensity, speed, is_light, FxPaintTag::Plasma)),
        ResolvedBorderPaint::Fire {
            color,
            intensity,
            speed,
            is_light,
        } => Some((color, intensity, speed, is_light, FxPaintTag::Fire)),
        ResolvedBorderPaint::LiquidMetal {
            color,
            intensity,
            speed,
            is_light,
        } => Some((color, intensity, speed, is_light, FxPaintTag::LiquidMetal)),
        ResolvedBorderPaint::BrushedMetal {
            color,
            intensity,
            is_light,
        } => Some((color, intensity, 0.0, is_light, FxPaintTag::BrushedMetal)),
        _ => None,
    }
}

fn blend_fx_paint(
    a: &ResolvedBorderLayer,
    b: &ResolvedBorderLayer,
    t: f32,
) -> (ResolvedBorderPaint, f32) {
    let (Some((ca, ia, sa, _, tag_a)), Some((cb, ib, sb, is_light, tag_b))) =
        (extract_fx_fields(&a.paint), extract_fx_fields(&b.paint))
    else {
        return (
            b.paint.clone(),
            lerp(a.opacity, b.opacity, t).clamp(0.0, 1.0),
        );
    };
    if tag_a != tag_b {
        return (
            b.paint.clone(),
            lerp(a.opacity, b.opacity, t).clamp(0.0, 1.0),
        );
    }
    let blended = lerp_color_with_opacity(
        ColorOpacity {
            color: ca,
            opacity: a.opacity,
        },
        ColorOpacity {
            color: cb,
            opacity: b.opacity,
        },
        t,
    );
    let intensity = lerp(ia, ib, t).max(0.0);
    let speed = lerp(sa, sb, t).max(0.0);
    let paint = match tag_b {
        FxPaintTag::Plasma => ResolvedBorderPaint::PlasmaLightning {
            color: blended.color,
            intensity,
            speed,
            is_light,
        },
        FxPaintTag::Fire => ResolvedBorderPaint::Fire {
            color: blended.color,
            intensity,
            speed,
            is_light,
        },
        FxPaintTag::LiquidMetal => ResolvedBorderPaint::LiquidMetal {
            color: blended.color,
            intensity,
            speed,
            is_light,
        },
        FxPaintTag::BrushedMetal => ResolvedBorderPaint::BrushedMetal {
            color: blended.color,
            intensity,
            is_light,
        },
    };
    (paint, blended.opacity)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use kylver_core::{
        BorderDashSpec, BorderPlacement, GlowPlacement, GlowPulseSpec, GradientKind, WindowId,
    };
    use rune::Color;

    use super::*;

    fn static_decoration(transition_enabled: bool) -> ResolvedDecoration {
        ResolvedDecoration {
            enabled: true,
            radii: [8.0; 4],
            continuous_corners: true,
            borders: vec![ResolvedBorderLayer {
                widths: [2.0; 4],
                placement: BorderPlacement::Outside,
                inset: 0.0,
                paint: ResolvedBorderPaint::Solid(Color::WHITE),
                dash: None,
                opacity: 1.0,
            }],
            shadows: Vec::new(),
            glows: Vec::new(),
            transition_enabled,
            spring_stiffness: 420.0,
            spring_damping: 34.0,
        }
    }

    fn conic_decoration(transition_enabled: bool) -> ResolvedDecoration {
        ResolvedDecoration {
            enabled: true,
            radii: [8.0; 4],
            continuous_corners: true,
            borders: vec![ResolvedBorderLayer {
                widths: [3.0; 4],
                placement: BorderPlacement::Outside,
                inset: 0.0,
                paint: ResolvedBorderPaint::Gradient {
                    kind: GradientKind::Conic,
                    angle_deg: 0.0,
                    speed_deg_per_sec: 45.0,
                    stops: vec![
                        ResolvedGradientStop {
                            pos: 0.0,
                            color: Color::WHITE,
                        },
                        ResolvedGradientStop {
                            pos: 1.0,
                            color: Color::BLACK,
                        },
                    ],
                },
                dash: None,
                opacity: 1.0,
            }],
            shadows: Vec::new(),
            glows: Vec::new(),
            transition_enabled,
            spring_stiffness: 420.0,
            spring_damping: 34.0,
        }
    }

    fn dashed_decoration(transition_enabled: bool) -> ResolvedDecoration {
        let mut decoration = static_decoration(transition_enabled);
        decoration.borders[0].dash = Some(BorderDashSpec {
            dash: 8.0,
            gap: 4.0,
            phase: 0.0,
            speed: 24.0,
        });
        decoration
    }

    fn pulse_glow_decoration(transition_enabled: bool) -> ResolvedDecoration {
        ResolvedDecoration {
            enabled: true,
            radii: [8.0; 4],
            continuous_corners: true,
            borders: Vec::new(),
            shadows: Vec::new(),
            glows: vec![ResolvedGlowLayer {
                placement: GlowPlacement::Outer,
                x: 0.0,
                y: 0.0,
                blur: 14.0,
                spread: 2.0,
                color: Color::WHITE,
                opacity: 0.6,
                pulse: Some(GlowPulseSpec {
                    period_secs: 2.0,
                    min_opacity: 0.2,
                    max_opacity: 0.9,
                }),
            }],
            transition_enabled,
            spring_stiffness: 420.0,
            spring_damping: 34.0,
        }
    }

    fn assert_continuous(animator: &DecorationAnimator) {
        assert!(animator.any_continuous);
        assert!(animator.is_animating());
    }

    fn assert_idle(animator: &DecorationAnimator) {
        assert!(!animator.any_continuous);
        assert!(!animator.is_animating());
    }

    #[test]
    fn new_window_with_continuous_decoration_sets_any_continuous_immediately() {
        for (name, dec) in [
            ("conic", conic_decoration(true)),
            ("dashed", dashed_decoration(true)),
            ("pulse_glow", pulse_glow_decoration(true)),
        ] {
            let mut animator = DecorationAnimator::new();
            let id = WindowId(1);
            assert!(animator.set_target(id, dec.clone(), true));
            assert_new_continuous(&animator, id, name);

            // When animations are disabled, a brand-new continuous window must not animate.
            let mut disabled_animator = DecorationAnimator::new();
            assert!(disabled_animator.set_target(id, dec, false));
            assert_new_disabled(&disabled_animator, id, name);
        }
    }

    fn assert_new_continuous(animator: &DecorationAnimator, id: WindowId, name: &str) {
        assert!(
            animator.any_continuous,
            "{name}: any_continuous must be true immediately after set_target"
        );
        assert!(
            animator.is_animating(),
            "{name}: is_animating() must be true immediately for new continuous window"
        );
        assert!(
            animator.is_window_transitioning(id, true),
            "{name}: is_window_transitioning(id, true) must match is_animating()"
        );
    }

    fn assert_new_disabled(disabled_animator: &DecorationAnimator, id: WindowId, name: &str) {
        assert!(
            !disabled_animator.any_continuous,
            "{name}: any_continuous must remain false when animations_enabled is false"
        );
        assert!(!disabled_animator.is_animating());
        assert!(!disabled_animator.is_window_transitioning(id, false));
    }

    fn change_target(animator: &mut DecorationAnimator, id: WindowId, target: ResolvedDecoration) {
        assert!(animator.set_target(id, target, true));
    }

    #[test]
    fn updating_settled_window_between_static_and_continuous_keeps_any_continuous_exact() {
        let mut animator = DecorationAnimator::new();
        let w1 = WindowId(1);
        let w2 = WindowId(2);

        // Start settled with static decoration.
        assert!(animator.set_target(w1, static_decoration(false), true));
        assert_idle(&animator);

        // 1. Snapped update (transition_enabled = false): no spring, yet is_animating() must
        //    immediately become true via any_continuous.
        assert!(animator.set_target(w1, conic_decoration(false), true));
        assert_continuous(&animator);
        assert!(animator.is_window_transitioning(w1, true));

        // 2. Snapped update back to static on the sole continuous window must immediately clear
        //    any_continuous and is_animating().
        assert!(animator.set_target(w1, static_decoration(false), true));
        assert_idle(&animator);
        assert!(!animator.is_window_transitioning(w1, true));

        // 3. Updating from disabled -> continuous (snapped) also activates any_continuous.
        change_target(&mut animator, w1, ResolvedDecoration::disabled());
        assert!(!animator.is_animating());
        change_target(&mut animator, w1, dashed_decoration(true));
        assert_continuous(&animator);
        // Updating continuous -> disabled (snapped) clears any_continuous immediately.
        change_target(&mut animator, w1, ResolvedDecoration::disabled());
        assert_idle(&animator);

        // 4. Spring-transitioned update static -> continuous -> static:
        change_target(&mut animator, w1, static_decoration(true));
        assert!(!animator.is_animating());
        change_target(&mut animator, w1, pulse_glow_decoration(true));
        assert!(
            animator.is_animating(),
            "spring transition into continuous decoration must animate immediately"
        );
        // Settle the spring; continuous glow must keep is_animating() true afterward.
        for _ in 0..180 {
            assert!(animator.step(1.0 / 60.0, true));
        }
        assert_continuous(&animator);

        // Add a second continuous window w2, then spring w1 back to static.
        change_target(&mut animator, w2, conic_decoration(false));
        change_target(&mut animator, w1, static_decoration(true));
        assert!(animator.is_animating());
        for _ in 0..180 {
            assert!(animator.step(1.0 / 60.0, true));
        }
        // w2 is still continuous -> must remain animating.
        assert_continuous(&animator);

        // Snapping w2 back to static leaves zero continuous or springing windows.
        assert!(animator.set_target(w2, static_decoration(false), true));
        assert_idle(&animator);
    }

    #[test]
    fn spring_from_continuous_to_static_animates_until_settled_then_clears_any_continuous() {
        let mut animator = DecorationAnimator::new();
        let w1 = WindowId(7);

        assert!(animator.set_target(w1, conic_decoration(true), true));
        assert_continuous(&animator);

        // Spring back to static decoration (transition_enabled = true).
        change_target(&mut animator, w1, static_decoration(true));
        assert!(animator.is_animating());

        // On first step, conic border blends to solid target so continuous drops while spring
        // remains in flight until settled.
        assert!(animator.step(1.0 / 60.0, true));
        assert_spring_only(&animator);

        let mut settled = false;
        for _ in 0..240 {
            if !animator.step(1.0 / 60.0, true) {
                settled = true;
                break;
            }
        }
        assert!(settled, "spring must settle to idle");
        assert_idle(&animator);
    }

    fn assert_spring_only(animator: &DecorationAnimator) {
        assert!(!animator.any_continuous);
        assert!(
            animator.is_animating(),
            "in-flight spring must keep is_animating() true even after continuous effect ends"
        );
    }

    #[test]
    fn toggling_animations_enabled_via_set_target_updates_any_continuous_and_reports_change() {
        let mut animator = DecorationAnimator::new();
        let w1 = WindowId(1);
        let conic = conic_decoration(false);

        assert!(animator.set_target(w1, conic.clone(), true));
        assert_continuous(&animator);

        // Same target with animations disabled must clear any_continuous and report change.
        assert!(animator.set_target(w1, conic.clone(), false));
        assert_idle(&animator);

        // Repeating with animations still disabled is a no-op.
        assert!(!animator.set_target(w1, conic.clone(), false));

        // Re-enabling animations with same target must restore any_continuous and report change.
        assert!(animator.set_target(w1, conic.clone(), true));
        assert_continuous(&animator);
        assert!(!animator.set_target(w1, conic, true));
    }

    #[test]
    fn pruning_windows_updates_any_continuous_accurately() {
        let mut animator = DecorationAnimator::new();
        let w_static = WindowId(1);
        let w_conic = WindowId(2);
        let w_pulse = WindowId(3);

        assert!(animator.set_target(w_static, static_decoration(false), true));
        assert!(animator.set_target(w_conic, conic_decoration(false), true));
        assert!(animator.set_target(w_pulse, pulse_glow_decoration(false), true));
        assert_continuous(&animator);

        // Pruning a static window leaves continuous windows active.
        let live: HashSet<WindowId> = [w_conic, w_pulse].into_iter().collect();
        assert!(animator.prune_closed(&live));
        assert_continuous(&animator);

        // Pruning one of two continuous windows keeps any_continuous true.
        assert!(animator.prune_closed_with(|id| id == w_pulse));
        assert_continuous(&animator);

        // Pruning the last continuous window immediately clears any_continuous.
        assert!(animator.prune_closed_with(|_| false));
        assert_idle(&animator);

        // When animations are disabled, pruning another window must not spuriously activate
        // any_continuous even though a remaining window has a continuous decoration.
        assert!(animator.set_target(w_static, static_decoration(false), false));
        assert!(animator.set_target(w_conic, conic_decoration(false), false));
        assert_disabled_prune(&mut animator, w_conic);
    }

    fn assert_disabled_prune(animator: &mut DecorationAnimator, w_conic: WindowId) {
        assert!(!animator.any_continuous);
        assert!(animator.prune_closed_with(|id| id == w_conic));
        assert_idle(animator);
    }

    #[test]
    fn premultiplied_linear_lerp_blends_linear_midpoint_without_alpha_fringing() {
        let black = Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let white = Color {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let mid = lerp_color(black, white, 0.5);
        assert!(
            (mid.r - 0.735).abs() < 0.01,
            "expected linear-light midpoint ~0.735 sRGB, got {}",
            mid.r
        );

        let clear_black = Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let opaque_blue = Color {
            r: 0.2,
            g: 0.6,
            b: 1.0,
            a: 1.0,
        };
        let half = lerp_color(clear_black, opaque_blue, 0.5);
        assert!((half.a - 0.5).abs() < 1e-4);
        assert!(
            (half.b - 1.0).abs() < 1e-3,
            "transparent black must not darken RGB"
        );
    }

    #[test]
    fn border_placement_mismatch_crossfades_then_settles_to_target() {
        let mut from = static_decoration(true);
        from.borders[0].placement = kylver_core::BorderPlacement::Outside;
        let mut to = static_decoration(true);
        to.borders[0].placement = kylver_core::BorderPlacement::Inside;

        let mut animator = DecorationAnimator::new();
        let w = WindowId(42);
        assert!(animator.set_target(w, from, true));
        assert!(animator.set_target(w, to.clone(), true));
        assert!(animator.step(0.05, true));

        let mid = animator.current(w).expect("mid decoration");
        assert_eq!(
            mid.borders.len(),
            2,
            "placement mismatch should crossfade two layers"
        );

        for _ in 0..240 {
            if !animator.step(1.0 / 60.0, true) {
                break;
            }
        }
        let settled = animator.current(w).expect("settled decoration");
        assert_eq!(settled.borders.len(), 1);
        assert_eq!(
            settled.borders[0].placement,
            kylver_core::BorderPlacement::Inside
        );
    }

    #[test]
    fn reduced_motion_applies_window_style_target_immediately() {
        let from = static_decoration(true);
        let mut to = static_decoration(true);
        to.borders[0].widths = [6.0; 4];

        let mut animator = DecorationAnimator::new();
        let w = WindowId(43);
        assert!(animator.set_target(w, from, false));
        assert!(animator.set_target(w, to, false));
        assert!(!animator.is_animating());
        assert_eq!(
            animator.current(w).expect("current").borders[0].widths,
            [6.0; 4]
        );
    }
}
