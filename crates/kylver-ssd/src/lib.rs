//! Layout-aware in-compositor Server-Side Decorations compiled to Rune GPU primitives:
//! borders (solid, per-side, vertical/angled/conic gradients, dashed), analytic Gaussian drop
//! shadows with interior hole punch-out for translucent windows, outer/inner glow, spring
//! transitions, and 9-slice / full-frame render planning.

pub mod animator;
pub mod compiler;
pub mod resolve;

use std::collections::HashSet;

use kylver_core::{DecorationProvider, WindowDecorationContext, WindowId};
use kylver_kit::KylverLook;
use kylver_tokens::SemanticTokens;

pub use animator::DecorationAnimator;
pub use compiler::{
    CompiledPass, CompiledWindowDecoration, DecorationPass, GradientRingEffect, RenderMode,
    compile_window_decoration,
};
pub use resolve::{
    BleedInsets, ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedGradientStop, ResolvedShadowLayer, resolve_color, resolve_spec,
};

/// Stateful compositor-side SSD engine coordinating token look caching, per-window spring
/// interpolation, and Rune decoration compilation.
pub struct SsdEngine {
    look: KylverLook,
    look_theme_revision: u64,
    animator: DecorationAnimator,
}

impl Default for SsdEngine {
    fn default() -> Self {
        Self::new(&SemanticTokens::dark_default(), 0)
    }
}

impl SsdEngine {
    /// Creates a new [`SsdEngine`] initialized with `tokens` at `theme_revision`.
    #[must_use]
    pub fn new(tokens: &SemanticTokens, theme_revision: u64) -> Self {
        Self {
            look: KylverLook::from_tokens(tokens),
            look_theme_revision: theme_revision,
            animator: DecorationAnimator::new(),
        }
    }

    /// Synchronizes the cached [`KylverLook`] whenever `theme_revision` advances.
    pub fn sync_theme(&mut self, tokens: &SemanticTokens, theme_revision: u64) {
        if self.look_theme_revision != theme_revision {
            self.look = KylverLook::from_tokens(tokens);
            self.look_theme_revision = theme_revision;
        }
    }

    /// Removes animation state for closed windows.
    pub fn prune_closed(&mut self, live: &HashSet<WindowId>) {
        self.animator.prune_closed(live);
    }

    /// Evaluates `provider` for `ctx`, updates the window's spring target, and returns the
    /// resolved target decoration.
    pub fn update_window(
        &mut self,
        provider: &mut impl DecorationProvider,
        ctx: &WindowDecorationContext,
        tokens: &SemanticTokens,
        theme_revision: u64,
    ) {
        self.sync_theme(tokens, theme_revision);
        let spec = provider.resolve(ctx, theme_revision);
        let resolved = resolve_spec(&spec, tokens, &self.look);
        self.animator
            .set_target(ctx.window_id, resolved, tokens.motion.animations_enabled);
    }

    /// Advances all active window decoration springs and continuous animation timers by `dt_secs`.
    /// Returns `true` if another animation frame is needed.
    pub fn tick(&mut self, dt_secs: f32, animations_enabled: bool) -> bool {
        self.animator.step(dt_secs, animations_enabled)
    }

    /// Returns `true` while any window decoration is mid-spring or running a continuous effect.
    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.animator.is_animating()
    }

    /// Compiles the current interpolated decoration for `window_id` at pixel dimensions
    /// `(window_w, window_h)`.
    #[must_use]
    pub fn compile_window(
        &self,
        window_id: WindowId,
        window_w: u32,
        window_h: u32,
        animations_enabled: bool,
    ) -> CompiledWindowDecoration {
        let Some(resolved) = self.animator.current(window_id) else {
            return CompiledWindowDecoration::empty();
        };
        compile_window_decoration(
            resolved,
            window_w,
            window_h,
            self.animator.elapsed_secs(),
            animations_enabled,
        )
    }
}

#[cfg(test)]
mod tests {
    use kylver_core::{
        BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, BorderWidths, ColorRef,
        CompiledDecorationSet, DecorationSpec, GradientKind, GradientStopSpec,
        WindowDecorationContext, WindowId,
    };
    use rune::render::{
        KIND_DASHED, KIND_EFFECT, KIND_GRADIENT, KIND_INSET, KIND_RECT, KIND_SHADOW,
    };

    use super::*;

    #[test]
    fn default_focused_window_compiles_nine_slice_underlay_and_overlay_with_punch_out() {
        let tokens = SemanticTokens::dark_default();
        let mut set = CompiledDecorationSet::builtin_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let ctx = WindowDecorationContext {
            window_id: WindowId(1),
            focused: true,
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut set, &ctx, &tokens, 1);
        let compiled = engine.compile_window(WindowId(1), 800, 600, true);

        // Rounded corners derived from base_radius(4.0) * scale(2.0) * roundness(1.0) = 8.0
        assert_eq!(compiled.client_radii, [8.0; 4]);
        assert!(compiled.continuous_corners);

        // Underlay: 1 drop shadow + 1 outer glow -> both KIND_SHADOW with interior hole punch-out
        let underlay = compiled.underlay.expect("underlay present");
        assert!(matches!(underlay.mode, RenderMode::NineSlice { .. }));
        assert_eq!(underlay.instances.len(), 2);
        for inst in &underlay.instances {
            assert_eq!(inst.params[1], KIND_SHADOW);
            assert!(
                inst.uv[2] > 0.0 && inst.uv[3] > 0.0,
                "punch-out hole must be set"
            );
        }

        // Overlay: 1 inner glow (KIND_INSET) + 1 solid border (KIND_RECT), 9-slice eligible
        let overlay = compiled.overlay.expect("overlay present");
        assert!(matches!(overlay.mode, RenderMode::NineSlice { .. }));
        assert_eq!(overlay.instances.len(), 2);
        assert_eq!(overlay.instances[0].params[1], KIND_INSET);
        assert_eq!(overlay.instances[1].params[1], KIND_RECT);
        assert_eq!(overlay.instances[1].fill, [0.0; 4]);
    }

    #[test]
    fn nine_slice_cache_key_is_invariant_to_window_resize() {
        let tokens = SemanticTokens::dark_default();
        let mut set = CompiledDecorationSet::builtin_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let ctx = WindowDecorationContext {
            window_id: WindowId(1),
            focused: false,
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut set, &ctx, &tokens, 1);

        let small = engine.compile_window(WindowId(1), 400, 300, true);
        let big = engine.compile_window(WindowId(1), 1920, 1080, true);

        assert_eq!(
            small.underlay.as_ref().expect("u").mode.cache_key(),
            big.underlay.as_ref().expect("u").mode.cache_key()
        );
        assert_eq!(
            small.overlay.as_ref().expect("o").mode.cache_key(),
            big.overlay.as_ref().expect("o").mode.cache_key()
        );
    }

    #[test]
    fn gradient_and_dashed_borders_emit_expected_rune_primitives() {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);

        // 1. Vertical 2-stop linear gradient -> native KIND_GRADIENT
        let vertical = DecorationSpec {
            borders: vec![BorderLayerSpec {
                widths: BorderWidths::Uniform(2.0),
                paint: BorderPaint::Gradient(BorderGradientSpec {
                    kind: GradientKind::Linear,
                    angle_deg: 90.0,
                    speed_deg_per_sec: 0.0,
                    stops: vec![
                        GradientStopSpec {
                            pos: 0.0,
                            color: ColorRef::token("border.accent"),
                        },
                        GradientStopSpec {
                            pos: 1.0,
                            color: ColorRef::token("text.success"),
                        },
                    ],
                }),
                ..BorderLayerSpec::default()
            }],
            shadows: Vec::new(),
            ..DecorationSpec::default()
        };
        let v_res = resolve_spec(&vertical, &tokens, &look);
        let v_comp = compile_window_decoration(&v_res, 640, 480, 0.0, true);
        let v_ov = v_comp.overlay.expect("vertical overlay");
        assert!(matches!(v_ov.mode, RenderMode::FullFrame { .. }));
        assert_eq!(v_ov.instances[0].params[1], KIND_GRADIENT);

        // 2. Conic 3-stop gradient -> KIND_EFFECT + GradientRingEffect payload
        let conic = DecorationSpec {
            borders: vec![BorderLayerSpec {
                widths: BorderWidths::Uniform(3.0),
                paint: BorderPaint::Gradient(BorderGradientSpec {
                    kind: GradientKind::Conic,
                    angle_deg: 45.0,
                    speed_deg_per_sec: 30.0,
                    stops: vec![
                        GradientStopSpec {
                            pos: 0.0,
                            color: ColorRef::token("border.accent"),
                        },
                        GradientStopSpec {
                            pos: 0.5,
                            color: ColorRef::token("border.danger"),
                        },
                        GradientStopSpec {
                            pos: 1.0,
                            color: ColorRef::token("border.accent"),
                        },
                    ],
                }),
                ..BorderLayerSpec::default()
            }],
            shadows: Vec::new(),
            ..DecorationSpec::default()
        };
        let c_res = resolve_spec(&conic, &tokens, &look);
        let c_comp = compile_window_decoration(&c_res, 640, 480, 1.0, true);
        let c_ov = c_comp.overlay.expect("conic overlay");
        assert_eq!(c_ov.instances[0].params[1], KIND_EFFECT);
        assert_eq!(c_ov.gradient_effects.len(), 1);
        assert_eq!(c_ov.gradient_effects[0].stop_count, 3);

        // 3. Dashed border -> native KIND_DASHED
        let dashed = DecorationSpec {
            borders: vec![BorderLayerSpec {
                dash: Some(BorderDashSpec {
                    dash: 10.0,
                    gap: 6.0,
                    phase: 0.0,
                    speed: 20.0,
                }),
                ..BorderLayerSpec::default()
            }],
            shadows: Vec::new(),
            ..DecorationSpec::default()
        };
        let d_res = resolve_spec(&dashed, &tokens, &look);
        let d_comp = compile_window_decoration(&d_res, 640, 480, 0.5, true);
        let d_ov = d_comp.overlay.expect("dashed overlay");
        assert_eq!(d_ov.instances[0].params[1], KIND_DASHED);
    }

    #[test]
    fn spring_transition_converges_and_settles_to_idle() {
        let tokens = SemanticTokens::dark_default();
        let mut set = CompiledDecorationSet::builtin_default();
        let mut engine = SsdEngine::new(&tokens, 1);

        let mut ctx = WindowDecorationContext {
            window_id: WindowId(5),
            focused: false,
            ..WindowDecorationContext::default()
        };
        engine.update_window(&mut set, &ctx, &tokens, 1);
        assert!(!engine.is_animating(), "initial state starts settled");

        ctx.focused = true;
        engine.update_window(&mut set, &ctx, &tokens, 1);
        assert!(
            engine.is_animating(),
            "focus change starts spring transition"
        );

        for _ in 0..120 {
            engine.tick(1.0 / 60.0, true);
        }
        assert!(
            !engine.is_animating(),
            "spring transition must settle to idle"
        );
    }
}
