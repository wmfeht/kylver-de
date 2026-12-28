// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::{DecorationTransitionSpec, GlowLayerSpec, GlowPlacement, GlowPulseSpec};

struct MapProvider(HashMap<WindowId, DecorationSpec>);
impl DecorationProvider for MapProvider {
    fn resolve(
        &mut self,
        ctx: &WindowDecorationContext<'_>,
        _theme_revision: u64,
    ) -> DecorationSpec {
        self.0.get(&ctx.window_id).cloned().unwrap_or_default()
    }
}

fn rotating_conic() -> DecorationSpec {
    DecorationSpec {
        borders: vec![BorderLayerSpec {
            widths: BorderWidths::Uniform(3.0),
            paint: BorderPaint::Gradient(BorderGradientSpec {
                kind: GradientKind::Conic,
                angle_deg: 0.0,
                speed_deg_per_sec: 40.0,
                stops: vec![
                    GradientStopSpec {
                        pos: 0.0,
                        color: ColorRef::token("border.accent"),
                    },
                    GradientStopSpec {
                        pos: 1.0,
                        color: ColorRef::token("border.danger"),
                    },
                ],
            }),
            ..BorderLayerSpec::default()
        }],
        shadows: Vec::new(),
        transition: DecorationTransitionSpec {
            enabled: false,
            ..DecorationTransitionSpec::default()
        },
        ..DecorationSpec::default()
    }
}

fn moving_dashes() -> DecorationSpec {
    DecorationSpec {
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
        transition: DecorationTransitionSpec {
            enabled: false,
            ..DecorationTransitionSpec::default()
        },
        ..DecorationSpec::default()
    }
}

fn pulsing_glow() -> DecorationSpec {
    DecorationSpec {
        glows: vec![GlowLayerSpec {
            placement: GlowPlacement::Outer,
            blur: 14.0,
            spread: 2.0,
            color: ColorRef::token("border.accent"),
            opacity: 0.6,
            pulse: Some(GlowPulseSpec {
                period_secs: 2.0,
                min_opacity: 0.2,
                max_opacity: 0.9,
            }),
            ..GlowLayerSpec::default()
        }],
        shadows: Vec::new(),
        transition: DecorationTransitionSpec {
            enabled: false,
            ..DecorationTransitionSpec::default()
        },
        ..DecorationSpec::default()
    }
}

#[test]
fn ssd_engine_is_animating_immediately_tracks_continuous_decorations_before_first_tick() {
    let conic_spec = rotating_conic();
    let dashed_spec = moving_dashes();
    let pulse_spec = pulsing_glow();
    let static_spec = DecorationSpec {
        borders: vec![BorderLayerSpec::default()],
        shadows: Vec::new(),
        transition: DecorationTransitionSpec {
            enabled: false,
            ..DecorationTransitionSpec::default()
        },
        ..DecorationSpec::default()
    };

    // 1. Brand-new window given each continuous decoration immediately reports
    //    SsdEngine::is_animating() == true without needing a prior tick().
    for (name, spec) in [
        ("conic", conic_spec.clone()),
        ("dashed", dashed_spec.clone()),
        ("pulse_glow", pulse_spec.clone()),
    ] {
        let tokens = SemanticTokens::dark_default();
        let mut engine = SsdEngine::new(&tokens, 1);
        let win = WindowId(50);
        let mut provider = MapProvider(HashMap::from([(win, spec)]));
        let ctx = WindowDecorationContext {
            window_id: win,
            ..WindowDecorationContext::default()
        };

        engine.update_window(&mut provider, &ctx, &tokens, 1);
        assert!(
            engine.is_window_transitioning(win, true),
            "{name}: window must report transitioning immediately"
        );
        assert!(
            engine.is_animating(),
            "{name}: SsdEngine::is_animating() must be true immediately before tick()"
        );
    }

    assert_live_updates(static_spec, conic_spec, dashed_spec);
}

fn assert_live_updates(
    static_spec: DecorationSpec,
    conic_spec: DecorationSpec,
    dashed_spec: DecorationSpec,
) {
    // 2. Updating an existing settled window from static -> continuous -> static and toggling
    //    tokens.motion.animations_enabled keeps is_animating() and revision() consistent.
    let mut tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);
    let win = WindowId(60);
    let mut provider = MapProvider(HashMap::from([(win, static_spec.clone())]));
    let mut ctx = WindowDecorationContext {
        window_id: win,
        focused: false,
        ..WindowDecorationContext::default()
    };

    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert!(!engine.is_animating());

    // Switch existing settled window to continuous (focused change invalidates fingerprint).
    provider.0.insert(win, conic_spec);
    ctx.focused = true;
    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert!(engine.is_animating());
    assert!(engine.is_window_transitioning(win, true));

    // Disabling animations at the same theme revision clears is_animating() and bumps revision.
    let rev_before_disable = engine.revision();
    tokens.motion.animations_enabled = false;
    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert!(!engine.is_animating());
    assert!(!engine.is_window_transitioning(win, false));
    assert!(engine.revision() > rev_before_disable);

    // Re-enabling animations restores is_animating() and bumps revision.
    let rev_before_enable = engine.revision();
    tokens.motion.animations_enabled = true;
    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert!(engine.is_animating());
    assert!(engine.revision() > rev_before_enable);

    // Switching the sole continuous window back to static immediately clears is_animating().
    provider.0.insert(win, static_spec);
    ctx.focused = false;
    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert!(!engine.is_animating());
    assert!(!engine.is_window_transitioning(win, true));

    // Pruning a newly added continuous window immediately clears is_animating().
    let win_dashed = WindowId(61);
    provider.0.insert(win_dashed, dashed_spec);
    let ctx_dashed = WindowDecorationContext {
        window_id: win_dashed,
        ..WindowDecorationContext::default()
    };
    engine.update_window(&mut provider, &ctx_dashed, &tokens, 1);
    assert!(engine.is_animating());
    let live: HashSet<WindowId> = [win].into_iter().collect();
    engine.prune_closed(&live);
    assert!(!engine.is_animating());
}

#[test]
fn plasma_lightning_pauses_continuous_animation_when_window_is_off_workspace() {
    let tokens = SemanticTokens::dark_default();
    let plasma_spec = DecorationSpec {
        borders: vec![BorderLayerSpec {
            widths: BorderWidths::Uniform(3.0),
            paint: BorderPaint::PlasmaLightning(kylver_core::BorderPlasmaSpec {
                color: ColorRef::token("border.accent"),
                intensity: 1.0,
                speed: 1.0,
            }),
            ..BorderLayerSpec::default()
        }],
        shadows: Vec::new(),
        ..DecorationSpec::default()
    };
    let win = WindowId(77);
    let mut provider = MapProvider(HashMap::from([(win, plasma_spec)]));
    let mut engine = SsdEngine::new(&tokens, 1);
    let ctx = WindowDecorationContext {
        window_id: win,
        focused: true,
        ..WindowDecorationContext::default()
    };

    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert!(engine.is_animating());
    assert!(engine.tick(0.016, true));

    let empty_visible: HashSet<WindowId> = HashSet::new();
    engine.set_visible_windows(&empty_visible, true);
    assert!(!engine.is_animating());
    assert!(!engine.tick(0.016, true));

    let restored_visible: HashSet<WindowId> = [win].into_iter().collect();
    engine.set_visible_windows(&restored_visible, true);
    assert!(engine.is_animating());
}
