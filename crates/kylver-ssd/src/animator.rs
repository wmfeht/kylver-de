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

    fn refresh_any_continuous(&mut self, animations_enabled: bool) {
        self.any_continuous = animations_enabled
            && self
                .windows
                .values()
                .any(|w| w.last_resolved.has_continuous_animation());
    }

    /// Removes animation state for closed windows using a caller-supplied liveness predicate.
    /// Returns `true` if at least one window was removed.
    pub fn prune_closed_with(&mut self, mut is_live: impl FnMut(WindowId) -> bool) -> bool {
        let before = self.windows.len();
        self.windows.retain(|&id, _| is_live(id));
        let removed = self.windows.len() != before;
        if removed && self.any_continuous {
            self.refresh_any_continuous(true);
        }
        removed
    }

    /// Removes animation state for closed windows. Returns `true` if at least one window was
    /// removed.
    pub fn prune_closed(&mut self, live: &HashSet<WindowId>) -> bool {
        self.prune_closed_with(|id| live.contains(&id))
    }

    /// Updates a window's target [`ResolvedDecoration`], starting or snapping its spring
    /// transition as appropriate. Returns `true` if the window's target, settled state, or active
    /// continuous animation state changed.
    pub fn set_target(
        &mut self,
        window_id: WindowId,
        target: ResolvedDecoration,
        animations_enabled: bool,
    ) -> bool {
        let prev_any_continuous = self.any_continuous;
        let changed = if let Some(entry) = self.windows.get_mut(&window_id) {
            entry.set_target(target, animations_enabled)
        } else {
            self.windows.insert(window_id, WindowAnimState::new(target));
            true
        };
        self.refresh_any_continuous(animations_enabled);
        changed || self.any_continuous != prev_any_continuous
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
        ResolvedDecoration {
            enabled: true,
            radii: [8.0; 4],
            continuous_corners: true,
            borders: vec![ResolvedBorderLayer {
                widths: [2.0; 4],
                placement: BorderPlacement::Outside,
                inset: 0.0,
                paint: ResolvedBorderPaint::Solid(Color::WHITE),
                dash: Some(BorderDashSpec {
                    dash: 8.0,
                    gap: 4.0,
                    phase: 0.0,
                    speed: 24.0,
                }),
                opacity: 1.0,
            }],
            shadows: Vec::new(),
            glows: Vec::new(),
            transition_enabled,
            spring_stiffness: 420.0,
            spring_damping: 34.0,
        }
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

            // When animations are disabled, a brand-new continuous window must not animate.
            let mut disabled_animator = DecorationAnimator::new();
            assert!(disabled_animator.set_target(id, dec, false));
            assert!(
                !disabled_animator.any_continuous,
                "{name}: any_continuous must remain false when animations_enabled is false"
            );
            assert!(!disabled_animator.is_animating());
            assert!(!disabled_animator.is_window_transitioning(id, false));
        }
    }

    #[test]
    fn updating_settled_window_between_static_and_continuous_keeps_any_continuous_exact() {
        let mut animator = DecorationAnimator::new();
        let w1 = WindowId(1);
        let w2 = WindowId(2);

        // Start settled with static decoration.
        assert!(animator.set_target(w1, static_decoration(false), true));
        assert!(!animator.any_continuous);
        assert!(!animator.is_animating());

        // 1. Snapped update (transition_enabled = false): no spring, yet is_animating() must
        //    immediately become true via any_continuous.
        assert!(animator.set_target(w1, conic_decoration(false), true));
        assert!(animator.any_continuous);
        assert!(animator.is_animating());
        assert!(animator.is_window_transitioning(w1, true));

        // 2. Snapped update back to static on the sole continuous window must immediately clear
        //    any_continuous and is_animating().
        assert!(animator.set_target(w1, static_decoration(false), true));
        assert!(!animator.any_continuous);
        assert!(!animator.is_animating());
        assert!(!animator.is_window_transitioning(w1, true));

        // 3. Updating from disabled -> continuous (snapped) also activates any_continuous.
        assert!(animator.set_target(w1, ResolvedDecoration::disabled(), true));
        assert!(!animator.is_animating());
        assert!(animator.set_target(w1, dashed_decoration(true), true));
        assert!(animator.any_continuous);
        assert!(animator.is_animating());
        // Updating continuous -> disabled (snapped) clears any_continuous immediately.
        assert!(animator.set_target(w1, ResolvedDecoration::disabled(), true));
        assert!(!animator.any_continuous);
        assert!(!animator.is_animating());

        // 4. Spring-transitioned update static -> continuous -> static:
        assert!(animator.set_target(w1, static_decoration(true), true));
        assert!(!animator.is_animating());
        assert!(animator.set_target(w1, pulse_glow_decoration(true), true));
        assert!(
            animator.is_animating(),
            "spring transition into continuous decoration must animate immediately"
        );
        // Settle the spring; continuous glow must keep is_animating() true afterward.
        for _ in 0..180 {
            assert!(animator.step(1.0 / 60.0, true));
        }
        assert!(animator.any_continuous);
        assert!(animator.is_animating());

        // Add a second continuous window w2, then spring w1 back to static.
        assert!(animator.set_target(w2, conic_decoration(false), true));
        assert!(animator.set_target(w1, static_decoration(true), true));
        assert!(animator.is_animating());
        for _ in 0..180 {
            assert!(animator.step(1.0 / 60.0, true));
        }
        // w2 is still continuous -> must remain animating.
        assert!(animator.any_continuous);
        assert!(animator.is_animating());

        // Snapping w2 back to static leaves zero continuous or springing windows.
        assert!(animator.set_target(w2, static_decoration(false), true));
        assert!(!animator.any_continuous);
        assert!(!animator.is_animating());
    }

    #[test]
    fn spring_from_continuous_to_static_animates_until_settled_then_clears_any_continuous() {
        let mut animator = DecorationAnimator::new();
        let w1 = WindowId(7);

        assert!(animator.set_target(w1, conic_decoration(true), true));
        assert!(animator.any_continuous);
        assert!(animator.is_animating());

        // Spring back to static decoration (transition_enabled = true).
        assert!(animator.set_target(w1, static_decoration(true), true));
        assert!(animator.is_animating());

        // On first step, conic border blends to solid target so continuous drops while spring
        // remains in flight until settled.
        assert!(animator.step(1.0 / 60.0, true));
        assert!(!animator.any_continuous);
        assert!(
            animator.is_animating(),
            "in-flight spring must keep is_animating() true even after continuous effect ends"
        );

        let mut settled = false;
        for _ in 0..240 {
            if !animator.step(1.0 / 60.0, true) {
                settled = true;
                break;
            }
        }
        assert!(settled, "spring must settle to idle");
        assert!(!animator.any_continuous);
        assert!(!animator.is_animating());
    }

    #[test]
    fn toggling_animations_enabled_via_set_target_updates_any_continuous_and_reports_change() {
        let mut animator = DecorationAnimator::new();
        let w1 = WindowId(1);
        let conic = conic_decoration(false);

        assert!(animator.set_target(w1, conic.clone(), true));
        assert!(animator.any_continuous);
        assert!(animator.is_animating());

        // Same target with animations disabled must clear any_continuous and report change.
        assert!(animator.set_target(w1, conic.clone(), false));
        assert!(!animator.any_continuous);
        assert!(!animator.is_animating());

        // Repeating with animations still disabled is a no-op.
        assert!(!animator.set_target(w1, conic.clone(), false));

        // Re-enabling animations with same target must restore any_continuous and report change.
        assert!(animator.set_target(w1, conic.clone(), true));
        assert!(animator.any_continuous);
        assert!(animator.is_animating());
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
        assert!(animator.any_continuous);
        assert!(animator.is_animating());

        // Pruning a static window leaves continuous windows active.
        let live: HashSet<WindowId> = [w_conic, w_pulse].into_iter().collect();
        assert!(animator.prune_closed(&live));
        assert!(animator.any_continuous);
        assert!(animator.is_animating());

        // Pruning one of two continuous windows keeps any_continuous true.
        assert!(animator.prune_closed_with(|id| id == w_pulse));
        assert!(animator.any_continuous);
        assert!(animator.is_animating());

        // Pruning the last continuous window immediately clears any_continuous.
        assert!(animator.prune_closed_with(|_| false));
        assert!(!animator.any_continuous);
        assert!(!animator.is_animating());

        // When animations are disabled, pruning another window must not spuriously activate
        // any_continuous even though a remaining window has a continuous decoration.
        assert!(animator.set_target(w_static, static_decoration(false), false));
        assert!(animator.set_target(w_conic, conic_decoration(false), false));
        assert!(!animator.any_continuous);
        assert!(animator.prune_closed_with(|id| id == w_conic));
        assert!(!animator.any_continuous);
        assert!(!animator.is_animating());
    }
}
