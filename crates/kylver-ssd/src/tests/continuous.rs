// SPDX-License-Identifier: MIT

use super::*;
use crate::resolve::{
    BorderDashSpec, BorderPlacement, GlowPlacement, GlowPulseSpec, GradientKind,
    ResolvedBorderLayer, ResolvedBorderPaint, ResolvedGlowLayer, ResolvedGradientStop,
};
use kylver_tokens::{BorderEffect, BorderStyleOverride, WindowStyleState};
use rune::Color;

fn rotating_conic_resolved() -> ResolvedDecoration {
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
                speed_deg_per_sec: 40.0,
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
        transition_enabled: false,
        spring_stiffness: 420.0,
        spring_damping: 34.0,
    }
}

fn moving_dashes_resolved() -> ResolvedDecoration {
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
                dash: 10.0,
                gap: 6.0,
                phase: 0.0,
                speed: 20.0,
            }),
            opacity: 1.0,
        }],
        shadows: Vec::new(),
        glows: Vec::new(),
        transition_enabled: false,
        spring_stiffness: 420.0,
        spring_damping: 34.0,
    }
}

fn pulsing_glow_resolved() -> ResolvedDecoration {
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
        transition_enabled: false,
        spring_stiffness: 420.0,
        spring_damping: 34.0,
    }
}

#[test]
fn continuous_animation_detection_tracks_conic_dashes_and_pulsing_glow() {
    assert!(rotating_conic_resolved().has_continuous_animation());
    assert!(moving_dashes_resolved().has_continuous_animation());
    assert!(pulsing_glow_resolved().has_continuous_animation());

    let mut static_res = rotating_conic_resolved();
    if let ResolvedBorderPaint::Gradient {
        ref mut speed_deg_per_sec,
        ..
    } = static_res.borders[0].paint
    {
        *speed_deg_per_sec = 0.0;
    }
    assert!(!static_res.has_continuous_animation());
}

#[test]
fn ssd_engine_tracks_drop_target_pulse_and_plasma_effect_as_continuous() {
    let mut tokens = SemanticTokens::dark_default();
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused)
        .border = Some(BorderStyleOverride {
        enabled: Some(true),
        thickness: Some(2.0),
        effect: Some(BorderEffect::PlasmaLightning),
        ..BorderStyleOverride::default()
    });
    let mut engine = SsdEngine::new(&tokens, 1);

    let win = WindowId(1);
    let ctx = WindowDecorationContext {
        window_id: win,
        focused: true,
        ..WindowDecorationContext::default()
    };
    engine.update_window(&ctx, &tokens, 1);
    assert!(engine.is_animating());
    let rev_before = engine.revision();
    assert!(engine.tick(0.016, true));
    assert!(engine.revision() > rev_before);

    let drop_tokens = SemanticTokens::dark_default();
    let mut drop_engine = SsdEngine::new(&drop_tokens, 1);
    let drop_ctx = WindowDecorationContext {
        window_id: WindowId(2),
        drop_target: true,
        ..WindowDecorationContext::default()
    };
    drop_engine.update_window(&drop_ctx, &drop_tokens, 1);
    assert!(drop_engine.is_animating());
    assert!(drop_engine.tick(0.016, true));

    drop_engine.prune_closed_with(|_| false);
    assert!(!drop_engine.is_animating());
}
