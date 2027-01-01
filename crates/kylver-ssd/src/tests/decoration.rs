// SPDX-License-Identifier: MIT

use super::*;
use crate::resolve::{
    BorderDashSpec, BorderPlacement, GlowPlacement, GradientKind, ResolvedBorderLayer,
    ResolvedBorderPaint, ResolvedGlowLayer, ResolvedGradientStop,
};
use rune::Color;

fn base_resolved() -> ResolvedDecoration {
    ResolvedDecoration {
        enabled: true,
        radii: [8.0; 4],
        continuous_corners: true,
        borders: Vec::new(),
        shadows: Vec::new(),
        glows: Vec::new(),
        transition_enabled: false,
        spring_stiffness: 420.0,
        spring_damping: 34.0,
    }
}

#[test]
fn default_focused_window_compiles_nine_slice_underlay_and_overlay() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);
    let ctx = WindowDecorationContext {
        window_id: WindowId(1),
        focused: true,
        ..WindowDecorationContext::default()
    };
    engine.update_window(&ctx, &tokens, 1);
    let compiled = engine.compile_window(WindowId(1), 800, 600, true);

    assert_eq!(compiled.client_radii, [8.0; 4]);
    assert!(compiled.continuous_corners);

    let underlay = compiled.underlay.expect("underlay present");
    assert!(matches!(underlay.mode, RenderMode::NineSlice { .. }));
    assert!(
        underlay
            .instances
            .iter()
            .any(|i| i.params[1] == KIND_SHADOW)
    );

    let overlay = compiled.overlay.expect("overlay present");
    assert!(matches!(overlay.mode, RenderMode::NineSlice { .. }));
    assert!(overlay.instances.iter().any(|i| i.params[1] == KIND_INSET));
    assert!(overlay.instances.iter().any(|i| i.params[1] == KIND_RECT));
}

#[test]
fn nine_slice_cache_key_is_invariant_to_window_resize() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);
    let ctx = WindowDecorationContext {
        window_id: WindowId(1),
        focused: false,
        ..WindowDecorationContext::default()
    };
    engine.update_window(&ctx, &tokens, 1);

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
fn gradient_dashed_plasma_fire_and_metal_borders_emit_expected_primitives() {
    let mut vertical = base_resolved();
    vertical.borders.push(ResolvedBorderLayer {
        widths: [2.0; 4],
        placement: BorderPlacement::Outside,
        inset: 0.0,
        paint: ResolvedBorderPaint::Gradient {
            kind: GradientKind::Linear,
            angle_deg: 90.0,
            speed_deg_per_sec: 0.0,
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
    });
    let v_comp = compile_window_decoration(&vertical, 640, 480, 0.0, true);
    assert_eq!(
        v_comp.overlay.expect("v overlay").instances[0].params[1],
        KIND_GRADIENT
    );

    let mut conic = vertical;
    if let ResolvedBorderPaint::Gradient { ref mut kind, .. } = conic.borders[0].paint {
        *kind = GradientKind::Conic;
    }
    let c_comp = compile_window_decoration(&conic, 640, 480, 0.0, true);
    assert_eq!(c_comp.overlay.expect("c overlay").gradient_effects.len(), 1);

    let mut dashed = base_resolved();
    dashed.borders.push(ResolvedBorderLayer {
        widths: [2.0; 4],
        placement: BorderPlacement::Outside,
        inset: 0.0,
        paint: ResolvedBorderPaint::Solid(Color::WHITE),
        dash: Some(BorderDashSpec {
            dash: 8.0,
            gap: 4.0,
            phase: 0.0,
            speed: 0.0,
        }),
        opacity: 1.0,
    });
    let d_comp = compile_window_decoration(&dashed, 640, 480, 0.0, true);
    assert_eq!(
        d_comp.overlay.expect("d overlay").instances[0].params[1],
        KIND_DASHED
    );

    let mut plasma = base_resolved();
    plasma.borders.push(ResolvedBorderLayer {
        widths: [2.0; 4],
        placement: BorderPlacement::Outside,
        inset: 0.0,
        paint: ResolvedBorderPaint::PlasmaLightning {
            color: Color::WHITE,
            intensity: 1.0,
            speed: 1.0,
            is_light: false,
        },
        dash: None,
        opacity: 1.0,
    });
    let p_comp = compile_window_decoration(&plasma, 640, 480, 0.0, true);
    let p_overlay = p_comp.overlay.expect("plasma overlay");
    assert_eq!(p_overlay.plasma_effects.len(), 1);
    assert_eq!(p_overlay.instances[0].params[1], KIND_EFFECT);

    let mut fire = base_resolved();
    fire.borders.push(ResolvedBorderLayer {
        widths: [2.0, 0.0, 0.0, 0.0],
        placement: BorderPlacement::Outside,
        inset: 0.0,
        paint: ResolvedBorderPaint::Fire {
            color: Color::WHITE,
            intensity: 1.0,
            speed: 1.0,
            is_light: false,
        },
        dash: None,
        opacity: 1.0,
    });
    fire.glows.push(ResolvedGlowLayer {
        placement: GlowPlacement::Inner,
        x: 0.0,
        y: 0.0,
        blur: 6.0,
        spread: 0.0,
        color: Color::WHITE,
        opacity: 0.2,
        pulse: None,
    });
    let f_comp = compile_window_decoration(&fire, 640, 480, 0.0, true);
    assert_eq!(
        f_comp.underlay.expect("fire underlay").plasma_effects.len(),
        1
    );
    assert!(f_comp.overlay.is_some());
}
