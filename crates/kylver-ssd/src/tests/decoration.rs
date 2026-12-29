// SPDX-License-Identifier: MIT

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

    // Everfjord focused default: dual drop shadows (KIND_SHADOW with interior punch-out) and no border.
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
    assert!(compiled.overlay.is_none());

    // Border + inner glow spec compiles into a 9-slice overlay with KIND_INSET + KIND_RECT.
    let look = KylverLook::from_tokens(&tokens);
    let bordered = DecorationSpec {
        borders: vec![BorderLayerSpec {
            widths: BorderWidths::Uniform(2.0),
            paint: BorderPaint::Solid(ColorRef::token("border.accent")),
            ..BorderLayerSpec::default()
        }],
        glows: vec![kylver_core::GlowLayerSpec {
            placement: kylver_core::GlowPlacement::Inner,
            blur: 6.0,
            color: ColorRef::token("border.accent"),
            opacity: 0.20,
            ..kylver_core::GlowLayerSpec::default()
        }],
        ..DecorationSpec::default()
    };
    let resolved = resolve_spec(&bordered, &tokens, &look);
    let compiled_overlay = compile_window_decoration(&resolved, 800, 600, 0.0, true);
    let overlay = compiled_overlay.overlay.expect("overlay present");
    assert!(matches!(overlay.mode, RenderMode::NineSlice { .. }));
    assert_eq!(overlay.instances.len(), 2);
    assert_overlay_layers(&overlay);
}

fn assert_overlay_layers(overlay: &CompiledPass) {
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
    let vertical = gradient_border(
        2.0,
        BorderGradientSpec {
            kind: GradientKind::Linear,
            angle_deg: 90.0,
            speed_deg_per_sec: 0.0,
            stops: vec![stop(0.0, "border.accent"), stop(1.0, "text.success")],
        },
    );
    let v_res = resolve_spec(&vertical, &tokens, &look);
    let v_comp = compile_window_decoration(&v_res, 640, 480, 0.0, true);
    let v_ov = v_comp.overlay.expect("vertical overlay");
    assert!(matches!(v_ov.mode, RenderMode::FullFrame { .. }));
    assert_eq!(v_ov.instances[0].params[1], KIND_GRADIENT);

    // 2. Conic 3-stop gradient -> KIND_EFFECT + GradientRingEffect payload
    let conic = gradient_border(
        3.0,
        BorderGradientSpec {
            kind: GradientKind::Conic,
            angle_deg: 45.0,
            speed_deg_per_sec: 30.0,
            stops: vec![
                stop(0.0, "border.accent"),
                stop(0.5, "border.danger"),
                stop(1.0, "border.accent"),
            ],
        },
    );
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
fn plasma_lightning_border_compiles_effect_slot_and_animates() {
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let plasma = DecorationSpec {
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
    let p_res = resolve_spec(&plasma, &tokens, &look);
    assert!(p_res.has_continuous_animation());
    assert!(p_res.overlay_bleed().left >= 40);

    let p_ov_a = compile_window_decoration(&p_res, 640, 480, 0.25, true)
        .overlay
        .expect("plasma overlay t=0.25");
    let p_ov_b = compile_window_decoration(&p_res, 640, 480, 0.75, true)
        .overlay
        .expect("plasma overlay t=0.75");
    assert_animated_fx_pass(&p_ov_a, &p_ov_b, crate::BorderFxKind::PlasmaLightning);
}

#[test]
fn fire_border_compiles_into_underlay_with_top_bleed_and_animates() {
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let fire = DecorationSpec {
        borders: vec![BorderLayerSpec {
            widths: BorderWidths::Sides {
                top: 4.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            },
            paint: BorderPaint::Fire(kylver_core::BorderFireSpec {
                color: ColorRef::token("text.warning"),
                intensity: 1.0,
                speed: 1.0,
            }),
            ..BorderLayerSpec::default()
        }],
        shadows: Vec::new(),
        ..DecorationSpec::default()
    };
    let f_res = resolve_spec(&fire, &tokens, &look);
    assert!(
        f_res.has_continuous_animation()
            && f_res.has_underlay()
            && !f_res.has_overlay()
            && f_res.underlay_bleed().top >= 64
            && f_res.underlay_bleed().bottom == 0
    );

    let f_un_a = compile_window_decoration(&f_res, 640, 480, 0.25, true)
        .underlay
        .expect("fire underlay t=0.25");
    let f_un_b = compile_window_decoration(&f_res, 640, 480, 0.75, true)
        .underlay
        .expect("fire underlay t=0.75");
    assert_animated_fx_pass(&f_un_a, &f_un_b, crate::BorderFxKind::Fire);

    let fire_with_inner_glow = DecorationSpec {
        glows: vec![kylver_core::GlowLayerSpec {
            placement: kylver_core::GlowPlacement::Inner,
            blur: 8.0,
            opacity: 0.4,
            ..kylver_core::GlowLayerSpec::default()
        }],
        ..fire
    };
    let fg_res = resolve_spec(&fire_with_inner_glow, &tokens, &look);
    let fg_comp = compile_window_decoration(&fg_res, 640, 480, 0.25, true);
    assert!(
        matches!(
            fg_comp.underlay.expect("underlay").mode,
            RenderMode::FullFrame { .. }
        ) && matches!(
            fg_comp.overlay.expect("inner glow overlay").mode,
            RenderMode::NineSlice { .. }
        )
    );
}

#[test]
fn liquid_metal_border_compiles_in_overlay_respecting_placement_and_animates() {
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let metal_spec = |placement| DecorationSpec {
        borders: vec![BorderLayerSpec {
            widths: BorderWidths::Uniform(6.0),
            placement,
            paint: BorderPaint::LiquidMetal(kylver_core::BorderLiquidMetalSpec {
                color: ColorRef::token("border.accent"),
                intensity: 1.0,
                speed: 1.0,
            }),
            ..BorderLayerSpec::default()
        }],
        shadows: Vec::new(),
        ..DecorationSpec::default()
    };
    let out_res = resolve_spec(
        &metal_spec(kylver_core::BorderPlacement::Outside),
        &tokens,
        &look,
    );
    let in_res = resolve_spec(
        &metal_spec(kylver_core::BorderPlacement::Inside),
        &tokens,
        &look,
    );
    assert!(
        out_res.has_continuous_animation()
            && out_res.has_overlay()
            && !out_res.has_underlay()
            && out_res.overlay_bleed().top >= 7
            && in_res.overlay_bleed().top <= 1
    );

    let m_out_a = compile_window_decoration(&out_res, 640, 480, 0.25, true)
        .overlay
        .expect("metal outside t=0.25");
    let m_out_b = compile_window_decoration(&out_res, 640, 480, 0.75, true)
        .overlay
        .expect("metal outside t=0.75");
    let m_in = compile_window_decoration(&in_res, 640, 480, 0.25, true)
        .overlay
        .expect("metal inside");
    assert_animated_fx_pass(&m_out_a, &m_out_b, crate::BorderFxKind::LiquidMetal);
    assert!(
        m_out_a.plasma_effects[0].rect[2] > m_in.plasma_effects[0].rect[2] + 10.0,
        "Outside placement must expand the liquid metal outer shape concentrically beyond Inside"
    );
}

fn metal_spec(
    widths: BorderWidths,
    placement: kylver_core::BorderPlacement,
    radius: kylver_core::CornerRadiusSpec,
) -> DecorationSpec {
    DecorationSpec {
        radius,
        borders: vec![BorderLayerSpec {
            widths,
            placement,
            paint: BorderPaint::LiquidMetal(kylver_core::BorderLiquidMetalSpec {
                color: ColorRef::token("border.accent"),
                intensity: 1.0,
                speed: 1.0,
            }),
            ..BorderLayerSpec::default()
        }],
        shadows: Vec::new(),
        ..DecorationSpec::default()
    }
}

#[test]
fn liquid_metal_clamps_widths_preserves_center_square_corners_reduced_motion_and_blends() {
    use kylver_core::{BorderPlacement, CornerRadiusSpec};
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let resolve = |w, p, r| resolve_spec(&metal_spec(w, p, r), &tokens, &look);
    let thin = resolve(
        BorderWidths::Uniform(1.0),
        BorderPlacement::Outside,
        CornerRadiusSpec::zero(),
    );
    let huge = resolve(
        BorderWidths::Uniform(24.0),
        BorderPlacement::Outside,
        CornerRadiusSpec::uniform(8.0),
    );
    let side = resolve(
        BorderWidths::Sides {
            top: 6.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        },
        BorderPlacement::Center,
        CornerRadiusSpec::zero(),
    );
    assert_eq!(
        (
            thin.overlay_bleed().top,
            huge.overlay_bleed().top,
            side.overlay_bleed().left,
            side.overlay_bleed().top,
        ),
        (4, 17, 4, 4)
    );

    let thin_ov = compile_window_decoration(&thin, 640, 480, 0.25, true)
        .overlay
        .expect("thin overlay");
    let rm_a = compile_window_decoration(&side, 640, 480, 0.25, false)
        .overlay
        .expect("rm a");
    let rm_b = compile_window_decoration(&side, 640, 480, 1.25, false)
        .overlay
        .expect("rm b");
    assert_eq!(
        (
            thin_ov.plasma_effects[0].thickness,
            thin_ov.plasma_effects[0].radii,
            rm_a.mode.cache_key(),
        ),
        (3.0, [0.0; 4], rm_b.mode.cache_key())
    );

    let mut anim = crate::DecorationAnimator::new();
    let win = WindowId(7);
    anim.set_target(win, thin, true);
    anim.set_target(win, huge, true);
    anim.step(0.05, true);
    let cur = anim.current(win).expect("blended metal");
    assert!(matches!(
        cur.borders[0].paint,
        crate::ResolvedBorderPaint::LiquidMetal { .. }
    ));
}

#[test]
fn brushed_metal_compiles_compositor_border_clamps_widths_and_blends() {
    use kylver_core::{BorderBrushedMetalSpec, BorderPlacement, CornerRadiusSpec};
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let make_spec = |widths, placement, radius| DecorationSpec {
        radius,
        borders: vec![BorderLayerSpec {
            widths,
            placement,
            paint: BorderPaint::BrushedMetal(BorderBrushedMetalSpec {
                color: ColorRef::token("border.accent"),
                intensity: 1.0,
                speed: 1.0,
            }),
            ..BorderLayerSpec::default()
        }],
        shadows: Vec::new(),
        ..DecorationSpec::default()
    };

    let thin = resolve_spec(
        &make_spec(
            BorderWidths::Uniform(0.5),
            BorderPlacement::Outside,
            CornerRadiusSpec::zero(),
        ),
        &tokens,
        &look,
    );
    let huge = resolve_spec(
        &make_spec(
            BorderWidths::Uniform(24.0),
            BorderPlacement::Inside,
            CornerRadiusSpec::uniform(8.0),
        ),
        &tokens,
        &look,
    );
    assert!(!thin.has_continuous_animation());
    assert!(!thin.has_overlay());
    assert!(!thin.has_underlay());
    assert!(thin.visible_brushed_metal_borders().next().is_some());

    let compiled_thin = compile_window_decoration(&thin, 640, 480, 0.25, true);
    assert!(compiled_thin.overlay.is_none());
    let bm_thin = compiled_thin
        .brushed_metal_border
        .expect("brushed metal border compiled");
    assert_eq!(bm_thin.widths, [2.0; 4]);
    assert_eq!(bm_thin.outset, [2.0; 4]);
    assert_eq!(bm_thin.radii, [0.0; 4]);

    let compiled_huge = compile_window_decoration(&huge, 640, 480, 0.25, true);
    let bm_huge = compiled_huge
        .brushed_metal_border
        .expect("huge brushed metal border");
    assert_eq!(bm_huge.widths, [16.0; 4]);
    assert_eq!(bm_huge.outset, [0.0; 4]);

    let mut anim = crate::DecorationAnimator::new();
    let win = WindowId(8);
    anim.set_target(win, thin, true);
    anim.set_target(win, huge, true);
    anim.step(0.05, true);
    let cur = anim.current(win).expect("blended brushed metal");
    assert!(matches!(
        cur.borders[0].paint,
        crate::ResolvedBorderPaint::BrushedMetal { .. }
    ));
}

fn assert_animated_fx_pass(
    pass_a: &crate::CompiledPass,
    pass_b: &crate::CompiledPass,
    expected_kind: crate::BorderFxKind,
) {
    assert!(matches!(pass_a.mode, RenderMode::FullFrame { .. }));
    assert_eq!(
        (
            pass_a.instances[0].params[1],
            pass_a.plasma_effects.len(),
            pass_a.plasma_effects[0].kind
        ),
        (KIND_EFFECT, 1, expected_kind)
    );
    assert_ne!(pass_a.mode.cache_key(), pass_b.mode.cache_key());
}

fn gradient_border(width: f32, gradient: BorderGradientSpec) -> DecorationSpec {
    DecorationSpec {
        borders: vec![BorderLayerSpec {
            widths: BorderWidths::Uniform(width),
            paint: BorderPaint::Gradient(gradient),
            ..BorderLayerSpec::default()
        }],
        shadows: Vec::new(),
        ..DecorationSpec::default()
    }
}

fn stop(pos: f32, token: &str) -> GradientStopSpec {
    GradientStopSpec {
        pos,
        color: ColorRef::token(token),
    }
}

#[test]
fn drop_target_decoration_uses_nine_slice_fast_path_across_themes_and_respects_reduced_motion() {
    let set = CompiledDecorationSet::builtin_default();
    let drop_ctx = WindowDecorationContext {
        window_id: WindowId(42),
        drop_target: true,
        ..WindowDecorationContext::default()
    };
    let default_drop_spec = set.evaluate(&drop_ctx);

    // Also validate neon-style dual-tone solid rings + pulsing outer/inner glow stays 9-slice.
    let neon_drop_spec = DecorationSpec {
        borders: vec![
            BorderLayerSpec {
                widths: BorderWidths::Uniform(3.0),
                placement: kylver_core::BorderPlacement::Outside,
                paint: BorderPaint::Solid(ColorRef::token("text.success")),
                dash: None,
                ..BorderLayerSpec::default()
            },
            BorderLayerSpec {
                widths: BorderWidths::Uniform(1.5),
                placement: kylver_core::BorderPlacement::Inside,
                paint: BorderPaint::Solid(ColorRef::token_alpha("border.accent", 0.85)),
                dash: None,
                ..BorderLayerSpec::default()
            },
        ],
        glows: default_drop_spec.glows.clone(),
        ..default_drop_spec.clone()
    };

    let mut light_tokens = SemanticTokens::dark_default();
    light_tokens.is_light = true;

    for (label, tokens) in [
        ("dark", SemanticTokens::dark_default()),
        ("light", light_tokens),
    ] {
        let look = KylverLook::from_tokens(&tokens);
        for (pack, spec) in [("default", &default_drop_spec), ("neon", &neon_drop_spec)] {
            let resolved = resolve_spec(spec, &tokens, &look);
            assert_drop_target(label, pack, &resolved);
        }
    }
}

fn assert_drop_target(label: &str, pack: &str, resolved: &ResolvedDecoration) {
    let comp_t0 = compile_window_decoration(resolved, 800, 600, 0.0, true);
    let comp_t1 = compile_window_decoration(resolved, 800, 600, 0.9, true);

    let ul0 = comp_t0.underlay.as_ref().expect("drop_target underlay");
    let ov0 = comp_t0.overlay.as_ref().expect("drop_target overlay");
    assert!(
        matches!(ul0.mode, RenderMode::NineSlice { .. }),
        "{label}/{pack}: drop_target underlay must use NineSlice fast path"
    );
    assert!(
        matches!(ov0.mode, RenderMode::NineSlice { .. }),
        "{label}/{pack}: drop_target overlay must use NineSlice fast path"
    );
    assert!(
        ov0.instances
            .iter()
            .all(|inst| inst.params[1] != KIND_DASHED),
        "{label}/{pack}: drop_target must not emit KIND_DASHED instances"
    );
    // With animations enabled, breathing outer glow changes opacity between t=0 and t=0.9.
    let ul1 = comp_t1.underlay.as_ref().expect("drop_target underlay t1");
    assert_ne!(
        ul0.mode.cache_key(),
        ul1.mode.cache_key(),
        "{label}/{pack}: breathing drop_target glow must animate when animations_enabled"
    );

    // Reduced motion (`animations_enabled = false`) must freeze pulse statically.
    let rm_t0 = compile_window_decoration(resolved, 800, 600, 0.0, false);
    let rm_t1 = compile_window_decoration(resolved, 800, 600, 0.9, false);
    assert_eq!(
        rm_t0.underlay.expect("rm ul0").mode.cache_key(),
        rm_t1.underlay.expect("rm ul1").mode.cache_key(),
        "{label}/{pack}: reduced motion must freeze drop_target glow statically"
    );
}
