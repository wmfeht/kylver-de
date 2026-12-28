// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::{GlowLayerSpec, GlowPlacement, GlowPulseSpec};

#[test]
fn focus_swaps_borders_immediately_and_reverses_the_visible_glow() {
    let tokens = SemanticTokens::dark_default();
    let mut set = glow_focus_decoration_set();
    let mut engine = SsdEngine::new(&tokens, 1);

    let mut ctx = WindowDecorationContext {
        window_id: WindowId(5),
        focused: false,
        ..WindowDecorationContext::default()
    };
    engine.update_window(&mut set, &ctx, &tokens, 1);
    let (idle, active) = focus_targets_for(&set);
    let id = ctx.window_id;

    ctx.focused = true;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    let current = engine.animator.current(id).expect("new focus");
    assert_eq!(current.borders, active.borders);
    assert!(current.glows.is_empty());
    assert!(engine.tick(0.045, true));
    let mid = engine.animator.current(id).expect("mid-fade").clone();
    assert_eq!(mid.borders, active.borders);
    assert!(mid.glows[0].opacity > 0.0 && mid.glows[0].opacity < active.glows[0].opacity);

    ctx.focused = false;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    let reversed = engine.animator.current(id).expect("focus lost");
    assert_eq!(reversed.borders, idle.borders);
    assert_eq!(reversed.glows, mid.glows);
    assert!(engine.tick(0.080, true));
    assert!(!engine.tick(0.020, true));
    assert_eq!(engine.animator.current(id), Some(&idle));

    ctx.focused = true;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    assert!(!engine.tick(0.090, true));
    assert_eq!(engine.animator.current(id), Some(&active));
}

#[test]
fn focus_fade_finishes_while_the_floating_shadow_keeps_moving() {
    let tokens = SemanticTokens::dark_default();
    let mut set = glow_focus_decoration_set();
    let mut engine = SsdEngine::new(&tokens, 1);
    let mut ctx = WindowDecorationContext::default();
    let id = ctx.window_id;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    ctx.floating = true;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    assert!(engine.tick(0.016, true));
    let before = engine
        .animator
        .current(id)
        .expect("floating")
        .shadows
        .clone();

    ctx.focused = true;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    let active = focus_targets_for(&set).1;
    assert!(engine.tick(0.090, true));
    let current = engine.animator.current(id).expect("focused");
    assert_eq!(current.borders, active.borders);
    assert_eq!(current.glows, active.glows);
    assert_ne!(current.shadows, before);

    ctx.focused = false;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    assert!(engine.tick(0.090, true));
    assert!(engine.animator.current(id).expect("idle").glows.is_empty());
    for _ in 0..3 {
        engine.tick(0.1, true);
    }
    assert!(!engine.is_animating(), "focus must not restart the spring");
}

#[test]
fn border_only_focus_settles_immediately_but_grabbing_still_uses_the_spring() {
    let tokens = SemanticTokens::dark_default();
    let mut set = glow_focus_decoration_set();
    let mut engine = SsdEngine::new(&tokens, 1);
    let mut ctx = WindowDecorationContext::default();
    for rule in &mut set.rules {
        rule.patch.glows = None;
    }
    engine.update_window(&mut set, &ctx, &tokens, 1);
    ctx.focused = true;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    assert!(!engine.is_animating());
    let border = focus_targets_for(&set).1.borders;
    let current = engine.animator.current(ctx.window_id).expect("focused");
    assert_eq!(current.borders, border);

    ctx.grabbed = true;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    let grabbed = engine.animator.current(ctx.window_id).expect("grabbed");
    assert_eq!(grabbed.borders, border);
    assert!(engine.tick(0.1, true));
}

#[test]
fn update_window_caches_by_fingerprint_and_re_resolves_on_changes_or_prune() {
    struct CountingProvider {
        inner: CompiledDecorationSet,
        calls: usize,
    }

    impl DecorationProvider for CountingProvider {
        fn resolve(
            &mut self,
            ctx: &WindowDecorationContext<'_>,
            theme_revision: u64,
        ) -> DecorationSpec {
            self.calls += 1;
            self.inner.resolve(ctx, theme_revision)
        }
    }

    let tokens = SemanticTokens::dark_default();
    let mut provider = CountingProvider {
        inner: CompiledDecorationSet::builtin_default(),
        calls: 0,
    };
    let mut engine = SsdEngine::new(&tokens, 1);

    let mut ctx = WindowDecorationContext {
        window_id: WindowId(7),
        focused: false,
        title: "Terminal",
        scale: 1.0,
        ..WindowDecorationContext::default()
    };

    // First call resolves; repeated identical calls hit the fingerprint cache.
    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert_eq!(provider.calls, 1);
    for _ in 0..10 {
        engine.update_window(&mut provider, &ctx, &tokens, 1);
    }
    assert_eq!(provider.calls, 1);

    // Focus change invalidates cache immediately.
    ctx.focused = true;
    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert_eq!(provider.calls, 2);
    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert_eq!(provider.calls, 2);

    // Scale change invalidates cache.
    ctx.scale = 0.65;
    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert_eq!(provider.calls, 3);

    // Title change invalidates cache.
    ctx.title = "Editor";
    engine.update_window(&mut provider, &ctx, &tokens, 1);
    assert_eq!(provider.calls, 4);

    // Theme revision bump invalidates cache.
    engine.update_window(&mut provider, &ctx, &tokens, 2);
    assert_eq!(provider.calls, 5);
    engine.update_window(&mut provider, &ctx, &tokens, 2);
    assert_eq!(provider.calls, 5);

    // Pruning closed window removes both animation state and fingerprint entry.
    engine.prune_closed_with(|id| id != WindowId(7));
    assert!(engine.animator.current(WindowId(7)).is_none());
    assert!(!engine.resolved_fingerprints.contains_key(&WindowId(7)));

    // Re-adding window resolves again.
    engine.update_window(&mut provider, &ctx, &tokens, 2);
    assert_eq!(provider.calls, 6);
}

#[test]
fn animator_step_stays_settled_and_prunes_closed_windows_with_predicate() {
    let (unfocused, focused) = focus_targets();
    let mut animator = DecorationAnimator::new();
    animator.set_target(WindowId(1), unfocused.clone(), true);
    animator.set_target(WindowId(2), unfocused, true);
    assert!(!animator.is_animating());
    assert!(!animator.step(1.0 / 60.0, true));

    // Transition WindowId(1) -> focused, then step to rest.
    animator.set_target(WindowId(1), focused.clone(), true);
    assert!(animator.is_animating());
    for _ in 0..180 {
        if !animator.step(1.0 / 60.0, true) {
            break;
        }
    }
    assert!(!animator.is_animating());
    assert_eq!(animator.current(WindowId(1)), Some(&focused));

    // Pointer identity of last_resolved's border buffer stays stable on subsequent idle steps
    // because settled windows must not re-clone `target` into `last_resolved`.
    let settled_ptr = animator.current(WindowId(1)).expect("w1").borders.as_ptr();
    for _ in 0..10 {
        assert!(!animator.step(1.0 / 60.0, true));
    }
    assert_eq!(
        animator.current(WindowId(1)).expect("w1").borders.as_ptr(),
        settled_ptr,
        "settled step must not re-clone target into last_resolved"
    );

    assert_pruning(&mut animator);
}

fn assert_pruning(animator: &mut DecorationAnimator) {
    // prune_closed_with drops only non-live windows.
    assert!(animator.prune_closed_with(|id| id == WindowId(1)));
    assert!(!animator.prune_closed_with(|id| id == WindowId(1)));
    assert!(animator.current(WindowId(1)).is_some());
    assert!(animator.current(WindowId(2)).is_none());
}

fn glow_focus_decoration_set() -> CompiledDecorationSet {
    let mut set = CompiledDecorationSet::builtin_default();
    for rule in &mut set.rules {
        if rule.when.focused == Some(true) {
            rule.patch.borders = Some(vec![BorderLayerSpec {
                widths: BorderWidths::Uniform(2.0),
                paint: BorderPaint::Solid(ColorRef::token("border.accent")),
                ..BorderLayerSpec::default()
            }]);
            rule.patch.shadows = None;
            rule.patch.glows = Some(vec![
                GlowLayerSpec {
                    placement: GlowPlacement::Outer,
                    blur: 14.0,
                    spread: 1.0,
                    color: ColorRef::token("border.accent"),
                    opacity: 0.28,
                    ..GlowLayerSpec::default()
                },
                GlowLayerSpec {
                    placement: GlowPlacement::Inner,
                    blur: 6.0,
                    spread: 0.0,
                    color: ColorRef::token("border.accent"),
                    opacity: 0.16,
                    ..GlowLayerSpec::default()
                },
            ]);
        }
    }
    set
}

fn focus_targets() -> (ResolvedDecoration, ResolvedDecoration) {
    focus_targets_for(&CompiledDecorationSet::builtin_default())
}

fn focus_targets_for(set: &CompiledDecorationSet) -> (ResolvedDecoration, ResolvedDecoration) {
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);

    let unfocused = resolve_spec(
        &set.evaluate(&WindowDecorationContext {
            window_id: WindowId(1),
            focused: false,
            ..WindowDecorationContext::default()
        }),
        &tokens,
        &look,
    );
    let focused = resolve_spec(
        &set.evaluate(&WindowDecorationContext {
            window_id: WindowId(1),
            focused: true,
            ..WindowDecorationContext::default()
        }),
        &tokens,
        &look,
    );

    (unfocused, focused)
}

#[test]
fn ssd_revision_and_window_transitioning_track_fade_settle_continuous_and_prune() {
    let tokens = SemanticTokens::dark_default();
    let mut set = CompiledDecorationSet::builtin_default();
    let mut engine = SsdEngine::new(&tokens, 1);

    let win_a = WindowId(10);
    let win_b = WindowId(20);
    assert_eq!(engine.revision(), 0);
    assert!(!engine.is_window_transitioning(win_a, true));

    // Same theme revision does not bump revision; new theme revision does.
    engine.sync_theme(&tokens, 1);
    assert_eq!(engine.revision(), 0);
    engine.sync_theme(&tokens, 2);
    assert_eq!(engine.revision(), 1);

    // Initial window registration bumps revision once and starts settled.
    let mut ctx_a = WindowDecorationContext {
        window_id: win_a,
        focused: false,
        title: "Alpha",
        ..WindowDecorationContext::default()
    };
    let ctx_b = WindowDecorationContext {
        window_id: win_b,
        focused: false,
        title: "Beta",
        ..WindowDecorationContext::default()
    };
    engine.update_window(&mut set, &ctx_a, &tokens, 2);
    assert_eq!(engine.revision(), 2);
    engine.update_window(&mut set, &ctx_b, &tokens, 2);
    assert_eq!(engine.revision(), 3);
    assert!(!engine.is_window_transitioning(win_a, true));
    assert!(!engine.is_window_transitioning(win_b, true));

    // Redundant updates and title-only changes with identical resolved decoration do not bump.
    engine.update_window(&mut set, &ctx_a, &tokens, 2);
    assert_eq!(engine.revision(), 3);
    ctx_a.title = "Alpha Renamed";
    engine.update_window(&mut set, &ctx_a, &tokens, 2);
    assert_eq!(engine.revision(), 3);

    // Idle ticks keep revision constant.
    for _ in 0..5 {
        assert!(!engine.tick(1.0 / 60.0, true));
        assert_eq!(engine.revision(), 3);
    }

    // Focus change starts a glow fade on win_a only and bumps revision.
    ctx_a.focused = true;
    engine.update_window(&mut set, &ctx_a, &tokens, 2);
    let after_focus_rev = engine.revision();
    assert_eq!(after_focus_rev, 4);
    assert!(engine.is_window_transitioning(win_a, true));
    assert!(!engine.is_window_transitioning(win_b, true));

    assert_settling(&mut engine, win_a, win_b, after_focus_rev);
    assert_pulse_lifecycle(&mut engine, &tokens);
}

fn assert_settling(engine: &mut SsdEngine, win_a: WindowId, win_b: WindowId, after_focus_rev: u64) {
    // Every mid-transition tick AND the final settling tick (when tick() returns false)
    // must bump revision so callers can switch back to steady-state 9-slice patches!
    let mut prev_rev = after_focus_rev;
    let mut mid_frames = 0_u32;
    let mut saw_settling_frame = false;
    for _ in 0..240 {
        let animating = engine.tick(1.0 / 60.0, true);
        let now_rev = engine.revision();
        assert!(
            now_rev > prev_rev,
            "revision must bump on every active AND final settling tick (animating={animating}, prev={prev_rev}, now={now_rev})"
        );
        prev_rev = now_rev;
        if animating {
            mid_frames += 1;
            assert!(engine.is_window_transitioning(win_a, true));
            assert!(!engine.is_window_transitioning(win_b, true));
        } else {
            saw_settling_frame = true;
            assert!(
                !engine.is_window_transitioning(win_a, true),
                "window must no longer report transitioning on settling frame"
            );
            break;
        }
    }
    assert!(mid_frames > 0, "expected multi-frame glow fade");
    assert!(saw_settling_frame, "glow must settle");

    // Subsequent idle ticks keep revision strictly constant.
    let settled_rev = engine.revision();
    for _ in 0..10 {
        assert!(!engine.tick(1.0 / 60.0, true));
        assert_eq!(engine.revision(), settled_rev);
    }
}

fn assert_pulse_lifecycle(engine: &mut SsdEngine, tokens: &SemanticTokens) {
    struct StaticProvider(DecorationSpec);
    impl DecorationProvider for StaticProvider {
        fn resolve(
            &mut self,
            _ctx: &WindowDecorationContext<'_>,
            _theme_revision: u64,
        ) -> DecorationSpec {
            self.0.clone()
        }
    }
    // Continuous animation (breathing glow) reports transitioning iff animations_enabled.
    let win_c = WindowId(30);
    let mut pulse_provider = StaticProvider(DecorationSpec {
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
        ..DecorationSpec::default()
    });
    let ctx_c = WindowDecorationContext {
        window_id: win_c,
        ..WindowDecorationContext::default()
    };
    engine.update_window(&mut pulse_provider, &ctx_c, tokens, 2);
    assert!(engine.is_window_transitioning(win_c, true));
    assert!(!engine.is_window_transitioning(win_c, false));

    let before_pulse_tick = engine.revision();
    assert!(engine.tick(1.0 / 60.0, true));
    assert!(engine.revision() > before_pulse_tick);

    assert_motion_toggle(engine);
    assert_pulse_prune(engine, win_c);
}

fn assert_motion_toggle(engine: &mut SsdEngine) {
    // Disabling animations stops continuous ticks (one transition tick, then idle).
    assert!(!engine.tick(1.0 / 60.0, false));
    let disabled_rev = engine.revision();
    assert!(!engine.tick(1.0 / 60.0, false));
    assert_eq!(engine.revision(), disabled_rev);

    // Re-enable continuous ticks so `any_continuous` is active, then prune win_c while
    // static windows win_a/win_b remain live: is_animating() must drop to false immediately
    // and subsequent idle ticks must keep revision strictly constant.
    assert!(engine.tick(1.0 / 60.0, true));
    assert!(engine.is_animating());
}

fn assert_pulse_prune(engine: &mut SsdEngine, win_c: WindowId) {
    // Pruning live windows is a no-op (revision unchanged); pruning closed win_c bumps.
    let before_prune = engine.revision();
    engine.prune_closed_with(|_| true);
    assert_eq!(engine.revision(), before_prune);

    engine.prune_closed_with(|id| id != win_c);
    let after_prune_rev = engine.revision();
    assert_eq!(after_prune_rev, before_prune + 1);
    assert!(!engine.is_window_transitioning(win_c, true));
    assert!(
        !engine.is_animating(),
        "pruning the last continuous window must clear any_continuous immediately"
    );
    for _ in 0..5 {
        assert!(!engine.tick(1.0 / 60.0, true));
        assert_eq!(
            engine.revision(),
            after_prune_rev,
            "subsequent idle ticks after pruning continuous window must not bump revision"
        );
    }

    // Second prune with same predicate removes nothing -> revision stays unchanged.
    engine.prune_closed_with(|id| id != win_c);
    assert_eq!(engine.revision(), after_prune_rev);
}

#[test]
fn update_window_snaps_in_flight_transition_when_animations_disabled_at_same_theme_revision() {
    let mut tokens = SemanticTokens::dark_default();
    tokens.motion.animations_enabled = true;
    let mut set = CompiledDecorationSet::builtin_default();
    let mut engine = SsdEngine::new(&tokens, 1);

    let win = WindowId(42);
    let mut ctx = WindowDecorationContext {
        window_id: win,
        focused: false,
        ..WindowDecorationContext::default()
    };
    engine.update_window(&mut set, &ctx, &tokens, 1);
    assert!(!engine.is_window_transitioning(win, true));

    // Trigger a glow fade on focus change.
    ctx.focused = true;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    assert!(engine.is_window_transitioning(win, true));
    assert!(engine.tick(1.0 / 60.0, true));
    assert!(engine.is_window_transitioning(win, true));

    // Flip animations_enabled from true -> false without changing ctx or theme_revision:
    // update_window must not short-circuit on the fingerprint cache, must snap the window
    // out of transitioning, and must bump revision().
    let rev_before_snap = engine.revision();
    tokens.motion.animations_enabled = false;
    engine.update_window(&mut set, &ctx, &tokens, 1);
    assert!(
        !engine.is_window_transitioning(win, false),
        "disabling animations mid-transition must snap window out of transitioning"
    );
    assert!(
        !engine.is_window_transitioning(win, true),
        "snapped window must be settled"
    );
    assert_eq!(
        engine.revision(),
        rev_before_snap + 1,
        "snapping mid-transition must bump revision"
    );

    // Repeated update_window with animations still disabled is a cache hit (no revision bump).
    let rev_after_snap = engine.revision();
    engine.update_window(&mut set, &ctx, &tokens, 1);
    assert_eq!(engine.revision(), rev_after_snap);
}

#[test]
fn animator_set_target_reports_changes_and_snaps_when_animations_disabled() {
    let (unfocused, focused) = focus_targets();
    let mut animator = DecorationAnimator::new();
    assert!(animator.set_target(WindowId(1), unfocused.clone(), true));
    assert!(!animator.set_target(WindowId(1), unfocused, true));

    assert_focus_transition(&mut animator, &focused);

    // Turning animations off snaps the in-flight transition to target and returns true.
    assert!(animator.set_target(WindowId(1), focused.clone(), false));
    assert_snapped(&mut animator, focused);
}

fn assert_focus_transition(animator: &mut DecorationAnimator, focused: &ResolvedDecoration) {
    // Start spring transition -> returns true and marks window transitioning.
    assert!(animator.set_target(WindowId(1), focused.clone(), true));
    assert!(animator.is_window_transitioning(WindowId(1), true));
    // Repeating the exact same target while still animating does not restart or claim change.
    assert!(!animator.set_target(WindowId(1), focused.clone(), true));
}

fn assert_snapped(animator: &mut DecorationAnimator, focused: ResolvedDecoration) {
    assert!(!animator.is_window_transitioning(WindowId(1), false));
    assert_eq!(animator.current(WindowId(1)), Some(&focused));
    // Now settled -> repeating returns false.
    assert!(!animator.set_target(WindowId(1), focused, false));
}
