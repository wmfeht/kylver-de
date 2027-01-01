// SPDX-License-Identifier: MIT

use super::*;
use crate::window_style_bridge::resolve_window_decoration;
use kylver_tokens::{BorderStyleOverride, GlowLayerOverride, GlowStyleOverride, WindowStyleState};

fn focus_targets() -> (ResolvedDecoration, ResolvedDecoration) {
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let theme = ThemeRef::new(&tokens, 1);
    let idle = resolve_window_decoration(
        &WindowDecorationContext {
            focused: false,
            ..WindowDecorationContext::default()
        },
        theme,
        &look,
    );
    let active = resolve_window_decoration(
        &WindowDecorationContext {
            focused: true,
            ..WindowDecorationContext::default()
        },
        theme,
        &look,
    );
    (idle, active)
}

#[test]
fn focus_swaps_borders_and_glows_immediately_without_fade() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);
    let (idle, active) = focus_targets();
    let mut ctx = WindowDecorationContext {
        window_id: WindowId(5),
        focused: false,
        ..WindowDecorationContext::default()
    };
    engine.update_window(&ctx, &tokens, 1);

    ctx.focused = true;
    engine.update_window(&ctx, &tokens, 1);
    assert!(!engine.is_animating());
    assert_eq!(engine.animator.current(ctx.window_id), Some(&active));
    assert!(!engine.tick(0.016, true));

    ctx.focused = false;
    engine.update_window(&ctx, &tokens, 1);
    assert!(!engine.is_animating());
    assert_eq!(engine.animator.current(ctx.window_id), Some(&idle));
    assert!(!engine.tick(0.016, true));
}

#[test]
fn focus_switch_snaps_glow_while_floating_shadow_keeps_moving() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);
    let mut ctx = WindowDecorationContext::default();
    let id = ctx.window_id;
    engine.update_window(&ctx, &tokens, 1);
    ctx.floating = true;
    engine.update_window(&ctx, &tokens, 1);
    assert!(engine.tick(0.016, true));
    let before = engine
        .animator
        .current(id)
        .expect("floating")
        .shadows
        .clone();

    ctx.focused = true;
    engine.update_window(&ctx, &tokens, 1);
    let active = resolve_window_decoration(
        &ctx,
        ThemeRef::new(&tokens, 1),
        &KylverLook::from_tokens(&tokens),
    );
    let snapped = engine.animator.current(id).expect("focused immediately");
    assert_eq!(snapped.borders, active.borders);
    assert_eq!(snapped.glows, active.glows);
    assert!(engine.tick(0.090, true));
    let current = engine.animator.current(id).expect("focused");
    assert_ne!(current.shadows, before);
}

#[test]
fn border_only_focus_settles_immediately_but_grabbing_still_uses_the_spring() {
    let mut tokens = SemanticTokens::dark_default();
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused)
        .glow = Some(GlowStyleOverride {
        enabled: Some(false),
        ..GlowStyleOverride::default()
    });
    let mut engine = SsdEngine::new(&tokens, 1);
    let mut ctx = WindowDecorationContext::default();
    engine.update_window(&ctx, &tokens, 1);
    ctx.focused = true;
    engine.update_window(&ctx, &tokens, 1);
    assert!(!engine.is_animating());

    ctx.grabbed = true;
    engine.update_window(&ctx, &tokens, 1);
    assert!(engine.tick(0.1, true));
}

#[test]
fn update_window_caches_by_fingerprint_and_re_resolves_on_theme_change_or_prune() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);
    let mut ctx = WindowDecorationContext {
        window_id: WindowId(7),
        focused: false,
        title: "Terminal",
        scale: 1.0,
        ..WindowDecorationContext::default()
    };

    engine.update_window(&ctx, &tokens, 1);
    let rev1 = engine.revision();
    for _ in 0..5 {
        engine.update_window(&ctx, &tokens, 1);
    }
    assert_eq!(engine.revision(), rev1);

    ctx.focused = true;
    engine.update_window(&ctx, &tokens, 1);
    assert!(engine.revision() > rev1);

    let rev2 = engine.revision();
    engine.update_window(&ctx, &tokens, 2);
    let rev3 = engine.revision();
    assert!(rev3 > rev2);
    engine.update_window(&ctx, &tokens, 2);
    assert_eq!(engine.revision(), rev3);

    engine.prune_closed_with(|id| id != WindowId(7));
    assert!(engine.animator.current(WindowId(7)).is_none());
    assert!(!engine.resolved_fingerprints.contains_key(&WindowId(7)));
}

#[test]
fn update_window_snaps_in_flight_transition_when_animations_disabled() {
    let mut tokens = SemanticTokens::dark_default();
    tokens.motion.animations_enabled = true;
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused)
        .border = Some(BorderStyleOverride {
        thickness: Some(4.0),
        ..BorderStyleOverride::default()
    });
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Dragging)
        .glow = Some(GlowStyleOverride {
        enabled: Some(true),
        outer: Some(GlowLayerOverride {
            opacity: Some(0.5),
            ..GlowLayerOverride::default()
        }),
        ..GlowStyleOverride::default()
    });
    let mut engine = SsdEngine::new(&tokens, 1);
    let win = WindowId(42);
    let mut ctx = WindowDecorationContext {
        window_id: win,
        ..WindowDecorationContext::default()
    };
    engine.update_window(&ctx, &tokens, 1);
    ctx.grabbed = true;
    engine.update_window(&ctx, &tokens, 1);
    assert!(engine.is_window_transitioning(win, true));
    assert!(engine.tick(1.0 / 60.0, true));

    let rev_before_snap = engine.revision();
    tokens.motion.animations_enabled = false;
    engine.update_window(&ctx, &tokens, 1);
    assert!(!engine.is_window_transitioning(win, false));
    assert!(!engine.is_window_transitioning(win, true));
    assert_eq!(engine.revision(), rev_before_snap + 1);
}

#[test]
fn animator_set_target_reports_changes_and_snaps_when_animations_disabled() {
    let (unfocused, focused) = focus_targets();
    let mut animator = DecorationAnimator::new();
    assert!(animator.set_target(WindowId(1), unfocused.clone(), true));
    assert!(!animator.set_target(WindowId(1), unfocused, true));

    let mut dragged = focused.clone();
    dragged.shadows[0].blur = 40.0;
    assert!(animator.set_target(WindowId(1), dragged.clone(), true));
    assert!(animator.is_window_transitioning(WindowId(1), true));
    assert!(!animator.set_target(WindowId(1), dragged.clone(), true));

    assert!(animator.set_target(WindowId(1), dragged.clone(), false));
    assert!(!animator.is_window_transitioning(WindowId(1), false));
    assert_eq!(animator.current(WindowId(1)), Some(&dragged));
    assert!(!animator.set_target(WindowId(1), dragged, false));
}
