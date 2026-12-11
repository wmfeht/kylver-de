//! Per-window spring transition reconciler and continuous animation clock for resolved
//! decorations.

use std::collections::{HashMap, HashSet};

use kylver_core::{SpringScalar, WindowId};
use rune::Color;

use crate::resolve::{
    ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedGradientStop, ResolvedShadowLayer,
};

const PROGRESS_EPS: f32 = 0.002;
const VELOCITY_EPS: f32 = 0.01;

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

struct WindowAnimState {
    from: ResolvedDecoration,
    target: ResolvedDecoration,
    progress: SpringScalar,
    omega: f32,
    last_resolved: ResolvedDecoration,
    settled: bool,
}

impl WindowAnimState {
    fn new(initial: ResolvedDecoration) -> Self {
        let omega = omega_from_stiffness(initial.spring_stiffness);
        Self {
            from: initial.clone(),
            target: initial.clone(),
            progress: SpringScalar::new(1.0),
            omega,
            last_resolved: initial,
            settled: true,
        }
    }

    fn set_target(&mut self, next: ResolvedDecoration, animations_enabled: bool) -> bool {
        let snap = !animations_enabled
            || !next.transition_enabled
            || !self.last_resolved.enabled
            || !next.enabled;

        if self.target == next {
            if snap && !self.settled {
                self.from = next.clone();
                self.progress.snap(1.0);
                self.last_resolved = next;
                self.settled = true;
                return true;
            }
            return false;
        }

        self.omega = omega_from_stiffness(next.spring_stiffness);

        if snap {
            self.from = next.clone();
            self.target = next.clone();
            self.progress.snap(1.0);
            self.last_resolved = next;
            self.settled = true;
        } else {
            self.from = self.last_resolved.clone();
            self.target = next;
            self.progress.snap(0.0);
            self.settled = false;
        }
        true
    }

    fn is_settled(&self) -> bool {
        (self.progress.value - 1.0).abs() <= PROGRESS_EPS
            && self.progress.velocity.abs() <= VELOCITY_EPS
    }

    fn step(&mut self, dt_secs: f32) -> WindowStepOutcome {
        if self.settled {
            return WindowStepOutcome {
                still_moving: false,
                changed: false,
            };
        }
        if self.is_settled() {
            self.progress.snap(1.0);
            self.last_resolved = self.target.clone();
            self.settled = true;
            return WindowStepOutcome {
                still_moving: false,
                changed: true,
            };
        }
        if dt_secs <= 0.0 {
            return WindowStepOutcome {
                still_moving: true,
                changed: false,
            };
        }
        let still_moving = self
            .progress
            .step(1.0, self.omega, dt_secs, PROGRESS_EPS, VELOCITY_EPS);
        let t = self.progress.value.clamp(0.0, 1.0);
        if !still_moving {
            self.last_resolved = self.target.clone();
            self.settled = true;
        } else {
            self.last_resolved = blend_decoration(&self.from, &self.target, t);
        }
        WindowStepOutcome {
            still_moving,
            changed: true,
        }
    }

    fn is_transitioning(&self) -> bool {
        !self.settled && !self.is_settled()
    }
}

/// Tracks spring transitions and continuous effect clocks for every managed window.
#[derive(Default)]
pub struct DecorationAnimator {
    windows: HashMap<WindowId, WindowAnimState>,
    elapsed_secs: f32,
    any_continuous: bool,
}

impl DecorationAnimator {
    /// Creates an empty decoration animator.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes animation state for closed windows using a caller-supplied liveness predicate.
    /// Returns `true` if at least one window was removed.
    pub fn prune_closed_with(&mut self, mut is_live: impl FnMut(WindowId) -> bool) -> bool {
        let before = self.windows.len();
        self.windows.retain(|&id, _| is_live(id));
        let removed = self.windows.len() != before;
        if removed && self.any_continuous {
            self.any_continuous = self
                .windows
                .values()
                .any(|w| w.last_resolved.has_continuous_animation());
        }
        removed
    }

    /// Removes animation state for closed windows. Returns `true` if at least one window was
    /// removed.
    pub fn prune_closed(&mut self, live: &HashSet<WindowId>) -> bool {
        self.prune_closed_with(|id| live.contains(&id))
    }

    /// Updates a window's target [`ResolvedDecoration`], starting or snapping its spring
    /// transition as appropriate. Returns `true` if the window's target or settled state changed.
    pub fn set_target(
        &mut self,
        window_id: WindowId,
        target: ResolvedDecoration,
        animations_enabled: bool,
    ) -> bool {
        if let Some(entry) = self.windows.get_mut(&window_id) {
            entry.set_target(target, animations_enabled)
        } else {
            self.windows.insert(window_id, WindowAnimState::new(target));
            true
        }
    }

    /// Advances all active window decoration springs and the continuous animation clock by
    /// `dt_secs`, reporting both whether another frame is needed and whether any tracked window's
    /// resolved state or continuous clock changed (including the final settling frame).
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
        let mut any_spring = false;
        let mut any_continuous = false;
        let mut changed = false;
        for entry in self.windows.values_mut() {
            let outcome = entry.step(dt);
            if outcome.still_moving {
                any_spring = true;
            }
            if outcome.changed {
                changed = true;
            }
            if animations_enabled && entry.last_resolved.has_continuous_animation() {
                any_continuous = true;
            }
        }
        self.any_continuous = any_continuous;
        if any_continuous != prev_any_continuous {
            changed = true;
        }
        if any_continuous && dt > 0.0 {
            self.elapsed_secs = (self.elapsed_secs + dt).rem_euclid(3600.0);
            changed = true;
        }
        StepOutcome {
            animating: any_spring || any_continuous,
            changed,
        }
    }

    /// Advances all active window decoration springs and the continuous animation clock by
    /// `dt_secs`. Returns `true` if any window is currently animating.
    pub fn step(&mut self, dt_secs: f32, animations_enabled: bool) -> bool {
        self.step_with_change(dt_secs, animations_enabled).animating
    }

    /// Returns the current interpolated [`ResolvedDecoration`] for `window_id`, if tracked.
    #[must_use]
    pub fn current(&self, window_id: WindowId) -> Option<&ResolvedDecoration> {
        self.windows.get(&window_id).map(|w| &w.last_resolved)
    }

    /// Returns the current continuous animation clock in seconds (wraps cleanly at 3600s).
    #[must_use]
    pub const fn elapsed_secs(&self) -> f32 {
        self.elapsed_secs
    }

    /// Returns `true` when `window_id` has an active unsettled spring transition or, when
    /// `animations_enabled` is `true`, a continuous decoration effect (marching dashed border,
    /// rotating gradient, or breathing glow).
    #[must_use]
    pub fn is_window_transitioning(&self, window_id: WindowId, animations_enabled: bool) -> bool {
        self.windows.get(&window_id).is_some_and(|entry| {
            entry.is_transitioning()
                || (animations_enabled && entry.last_resolved.has_continuous_animation())
        })
    }

    /// Returns `true` while any window has an in-flight spring transition or an active continuous
    /// effect (marching dashed border, rotating gradient, or breathing glow).
    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.any_continuous || self.windows.values().any(WindowAnimState::is_transitioning)
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: lerp(a.r, b.r, t).clamp(0.0, 1.0),
        g: lerp(a.g, b.g, t).clamp(0.0, 1.0),
        b: lerp(a.b, b.b, t).clamp(0.0, 1.0),
        a: lerp(a.a, b.a, t).clamp(0.0, 1.0),
    }
}

fn blend_decoration(a: &ResolvedDecoration, b: &ResolvedDecoration, t: f32) -> ResolvedDecoration {
    let radii = [
        lerp(a.radii[0], b.radii[0], t),
        lerp(a.radii[1], b.radii[1], t),
        lerp(a.radii[2], b.radii[2], t),
        lerp(a.radii[3], b.radii[3], t),
    ];

    let border_count = a.borders.len().max(b.borders.len());
    let mut borders = Vec::with_capacity(border_count);
    for i in 0..border_count {
        match (a.borders.get(i), b.borders.get(i)) {
            (Some(ba), Some(bb)) => borders.push(blend_border(ba, bb, t)),
            (Some(ba), None) => {
                let mut faded = ba.clone();
                faded.opacity *= 1.0 - t;
                if faded.opacity > 1e-4 {
                    borders.push(faded);
                }
            }
            (None, Some(bb)) => {
                let mut faded = bb.clone();
                faded.opacity *= t;
                if faded.opacity > 1e-4 {
                    borders.push(faded);
                }
            }
            (None, None) => {}
        }
    }

    let shadow_count = a.shadows.len().max(b.shadows.len());
    let mut shadows = Vec::with_capacity(shadow_count);
    for i in 0..shadow_count {
        match (a.shadows.get(i), b.shadows.get(i)) {
            (Some(sa), Some(sb)) => shadows.push(ResolvedShadowLayer {
                x: lerp(sa.x, sb.x, t),
                y: lerp(sa.y, sb.y, t),
                blur: lerp(sa.blur, sb.blur, t).max(0.0),
                spread: lerp(sa.spread, sb.spread, t),
                color: lerp_color(sa.color, sb.color, t),
                opacity: lerp(sa.opacity, sb.opacity, t).clamp(0.0, 1.0),
                punch_out: sb.punch_out,
            }),
            (Some(sa), None) => {
                let mut faded = *sa;
                faded.opacity *= 1.0 - t;
                if faded.opacity > 1e-4 {
                    shadows.push(faded);
                }
            }
            (None, Some(sb)) => {
                let mut faded = *sb;
                faded.opacity *= t;
                if faded.opacity > 1e-4 {
                    shadows.push(faded);
                }
            }
            (None, None) => {}
        }
    }

    let glow_count = a.glows.len().max(b.glows.len());
    let mut glows = Vec::with_capacity(glow_count);
    for i in 0..glow_count {
        match (a.glows.get(i), b.glows.get(i)) {
            (Some(ga), Some(gb)) if ga.placement == gb.placement => glows.push(ResolvedGlowLayer {
                placement: gb.placement,
                x: lerp(ga.x, gb.x, t),
                y: lerp(ga.y, gb.y, t),
                blur: lerp(ga.blur, gb.blur, t).max(0.0),
                spread: lerp(ga.spread, gb.spread, t),
                color: lerp_color(ga.color, gb.color, t),
                opacity: lerp(ga.opacity, gb.opacity, t).clamp(0.0, 1.0),
                pulse: gb.pulse,
            }),
            (Some(ga), Some(gb)) => {
                let mut out_a = *ga;
                out_a.opacity *= 1.0 - t;
                if out_a.opacity > 1e-4 {
                    glows.push(out_a);
                }
                let mut in_b = *gb;
                in_b.opacity *= t;
                if in_b.opacity > 1e-4 {
                    glows.push(in_b);
                }
            }
            (Some(ga), None) => {
                let mut faded = *ga;
                faded.opacity *= 1.0 - t;
                if faded.opacity > 1e-4 {
                    glows.push(faded);
                }
            }
            (None, Some(gb)) => {
                let mut faded = *gb;
                faded.opacity *= t;
                if faded.opacity > 1e-4 {
                    glows.push(faded);
                }
            }
            (None, None) => {}
        }
    }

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

fn blend_border(a: &ResolvedBorderLayer, b: &ResolvedBorderLayer, t: f32) -> ResolvedBorderLayer {
    let widths = [
        lerp(a.widths[0], b.widths[0], t).max(0.0),
        lerp(a.widths[1], b.widths[1], t).max(0.0),
        lerp(a.widths[2], b.widths[2], t).max(0.0),
        lerp(a.widths[3], b.widths[3], t).max(0.0),
    ];
    let paint = match (&a.paint, &b.paint) {
        (ResolvedBorderPaint::Solid(ca), ResolvedBorderPaint::Solid(cb)) => {
            ResolvedBorderPaint::Solid(lerp_color(*ca, *cb, t))
        }
        (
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
        ) if ka == kb && sa.len() == sb.len() => ResolvedBorderPaint::Gradient {
            kind: *kb,
            angle_deg: lerp(*aa, *ab, t),
            speed_deg_per_sec: *speed_deg_per_sec,
            stops: sa
                .iter()
                .zip(sb.iter())
                .map(|(x, y)| ResolvedGradientStop {
                    pos: lerp(x.pos, y.pos, t),
                    color: lerp_color(x.color, y.color, t),
                })
                .collect(),
        },
        _ => b.paint.clone(),
    };

    ResolvedBorderLayer {
        widths,
        placement: b.placement,
        inset: lerp(a.inset, b.inset, t),
        paint,
        dash: b.dash,
        opacity: lerp(a.opacity, b.opacity, t).clamp(0.0, 1.0),
    }
}
