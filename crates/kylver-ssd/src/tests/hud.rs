// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn overview_filter_bar_compiles_buckets_width_tints_zero_matches_and_shares_atlas() {
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let mut engine = SsdEngine::new(&tokens, 1);

    let atlas_ptr_before = std::ptr::from_ref(engine.glyph_atlas());
    assert_eq!(engine.glyph_atlas().rasterized(), 0);

    let base_spec = OverviewFilterBarSpec {
        query: "fire".to_owned(),
        matched_count: 2,
        total_count: 7,
        ghost_count: 0,
        workspace: 1,
        max_width: 405, // quantizes to 400
        ..OverviewFilterBarSpec::default()
    };

    let first = engine.compile_overview_hud(
        OverviewHudSpec::FilterBar(&base_spec),
        ThemeRef::new(&tokens, 1),
    );
    assert!(
        !first.instances.is_empty(),
        "filter bar must emit Rune instances"
    );
    assert_filter_dimensions(&first);
    assert_eq!(
        first.cache_key,
        overview_filter_bar_cache_key(&base_spec, 1)
    );
    assert_eq!(
        std::ptr::from_ref(engine.glyph_atlas()),
        atlas_ptr_before,
        "filter bar must share the single SsdEngine glyph atlas"
    );
    let rasterized_after_filter = engine.glyph_atlas().rasterized();
    assert!(
        rasterized_after_filter > 0 && !engine.glyph_atlas().data.is_empty(),
        "filter bar compilation must rasterize icon and text glyphs into the shared atlas"
    );

    // Minor width jitter inside the same 16px bucket hits cache cleanly.
    let mut jittered = base_spec.clone();
    jittered.max_width = 415; // still quantizes to 400
    let second = engine.compile_overview_hud(
        OverviewHudSpec::FilterBar(&jittered),
        ThemeRef::new(&tokens, 1),
    );
    assert_filter_hit(&second, &first);
    assert_eq!(engine.label_compiler.hud_cache_len(), 1);

    // Zero matches tints the counter badge with `look.text_danger`.
    let mut zero_match = base_spec.clone();
    zero_match.matched_count = 0;
    let zero_compiled = engine.compile_overview_hud(
        OverviewHudSpec::FilterBar(&zero_match),
        ThemeRef::new(&tokens, 1),
    );
    assert_ne!(zero_compiled.cache_key, first.cache_key);
    assert_danger_tint(&look, &zero_compiled, &first);
    assert_filter_invalidation(&mut engine, &tokens, &base_spec, &first);
    assert_long_query(&mut engine, &tokens);
    assert_caret(&look, &first);
    assert_filter_bounds();
    assert_hud_eviction(&mut engine, &tokens);
}

fn assert_filter_dimensions(first: &CompiledOverviewHud) {
    assert_eq!(first.width, 400);
    assert_eq!(first.width, quantize_filter_bar_width(405));
    assert_eq!(first.height, OVERVIEW_FILTER_BAR_HEIGHT);
}

fn assert_filter_hit(second: &CompiledOverviewHud, first: &CompiledOverviewHud) {
    assert_eq!(second.width, first.width);
    assert_eq!(second.cache_key, first.cache_key);
    assert_eq!(second.instances.len(), first.instances.len());
}

fn assert_danger_tint(
    look: &KylverLook,
    zero_compiled: &CompiledOverviewHud,
    first: &CompiledOverviewHud,
) {
    let danger_rgba = look.text_danger.premul_srgb(1.0);
    assert!(
        has_color(&zero_compiled.instances, danger_rgba),
        "0-match filter bar must tint match badge with text_danger"
    );
    assert!(
        !has_color(&first.instances, danger_rgba),
        "non-zero match filter bar must not use danger tint"
    );
}

fn assert_filter_invalidation(
    engine: &mut SsdEngine,
    tokens: &SemanticTokens,
    base_spec: &OverviewFilterBarSpec,
    first: &CompiledOverviewHud,
) {
    // Query change, total_count change, workspace change, and theme revision bump all
    // invalidate cache_key.
    let mut other_query = base_spec.clone();
    other_query.query = "firefox".to_owned();
    assert_ne!(
        engine
            .compile_overview_hud(
                OverviewHudSpec::FilterBar(&other_query),
                ThemeRef::new(tokens, 1)
            )
            .cache_key,
        first.cache_key
    );

    let mut other_total = base_spec.clone();
    other_total.total_count = 9;
    assert_ne!(
        engine
            .compile_overview_hud(
                OverviewHudSpec::FilterBar(&other_total),
                ThemeRef::new(tokens, 1)
            )
            .cache_key,
        first.cache_key
    );

    let mut other_ws = base_spec.clone();
    other_ws.workspace = 3;
    assert_ne!(
        engine
            .compile_overview_hud(
                OverviewHudSpec::FilterBar(&other_ws),
                ThemeRef::new(tokens, 1)
            )
            .cache_key,
        first.cache_key
    );

    let rev2 = engine.compile_overview_hud(
        OverviewHudSpec::FilterBar(base_spec),
        ThemeRef::new(tokens, 2),
    );
    assert_ne!(rev2.cache_key, first.cache_key);
}

fn assert_long_query(engine: &mut SsdEngine, tokens: &SemanticTokens) {
    // Very long query truncates strictly inside the quantized pill bounds without overflowing
    // the caret or counter badge.
    let long_spec = OverviewFilterBarSpec {
            query: "super-long-filter-query-that-must-truncate-cleanly-without-pushing-out-the-badge-0123456789"
                .to_owned(),
            matched_count: 1,
            total_count: 42,
            ghost_count: 0,
            workspace: 1,
            max_width: OVERVIEW_FILTER_BAR_MIN_WIDTH,
            ..OverviewFilterBarSpec::default()
        };
    let long_compiled = engine.compile_overview_hud(
        OverviewHudSpec::FilterBar(&long_spec),
        ThemeRef::new(tokens, 2),
    );
    assert_eq!(long_compiled.width, OVERVIEW_FILTER_BAR_MIN_WIDTH);
    assert_clipped(
        &long_compiled.instances,
        (long_compiled.width, long_compiled.height),
        "filter bar instance",
    );
}

fn assert_caret(look: &KylverLook, first: &CompiledOverviewHud) {
    // Verify the 2px x 16px accent caret rect is emitted inside the filter bar.
    let accent_rgba = look.text_accent.premul_srgb(1.0);
    assert!(
        first.instances.iter().any(|inst| {
            inst.params[1] == KIND_RECT
                && (inst.rect[2] - 2.0).abs() < 0.25
                && (inst.rect[3] - 16.0).abs() < 0.25
                && (inst.fill[0] - accent_rgba[0]).abs() < 1e-3
                && (inst.fill[1] - accent_rgba[1]).abs() < 1e-3
                && (inst.fill[2] - accent_rgba[2]).abs() < 1e-3
        }),
        "filter bar must emit the 2px x 16px accent caret rect"
    );
}

fn assert_filter_bounds() {
    // Width clamp bounds.
    assert_eq!(
        quantize_filter_bar_width(100),
        OVERVIEW_FILTER_BAR_MIN_WIDTH
    );
    assert_eq!(
        quantize_filter_bar_width(999),
        OVERVIEW_FILTER_BAR_MAX_WIDTH
    );
}

fn assert_hud_eviction(engine: &mut SsdEngine, tokens: &SemanticTokens) {
    // Bounded HUD cache eviction (> 32 distinct HUD entries).
    for i in 0..40_u32 {
        let _ = engine.compile_overview_hud(
            OverviewHudSpec::FilterBar(&OverviewFilterBarSpec {
                query: format!("q{i}"),
                matched_count: 1,
                total_count: 5,
                ghost_count: 0,
                workspace: 1,
                max_width: 400,
                ..OverviewFilterBarSpec::default()
            }),
            ThemeRef::new(tokens, 2),
        );
        assert!(
            engine.label_compiler.hud_cache_len() <= 32,
            "HUD cache must stay bounded at <= 32 entries, got {}",
            engine.label_compiler.hud_cache_len()
        );
    }
}

#[test]
fn overview_empty_state_handles_empty_workspace_vs_no_matches_bounds_and_shared_atlas() {
    let tokens = SemanticTokens::dark_default();
    let theme = ThemeRef::new(&tokens, 1);
    let mut engine = SsdEngine::new(&tokens, 1);

    // Compile a window label, a filter bar, and both empty-state modes on the same engine to
    // verify all three rasterize into the single shared atlas.
    let _label = engine.compile_window_label(
        &WindowLabelSpec {
            window_id: WindowId(1),
            title: "Terminal".to_owned(),
            app_id: "foot".to_owned(),
            ..WindowLabelSpec::default()
        },
        &tokens,
        1,
    );
    let atlas_after_label = engine.glyph_atlas().rasterized();
    assert!(atlas_after_label > 0);

    let empty_ws_spec = OverviewEmptyStateSpec {
        query: String::new(),
        workspace: 3,
        max_width: 350, // quantizes to 344 (280 + 4 * 16)
        ..OverviewEmptyStateSpec::default()
    };
    let empty_ws = engine.compile_overview_hud(OverviewHudSpec::EmptyState(&empty_ws_spec), theme);
    assert!(!empty_ws.instances.is_empty());
    assert_empty_dimensions(&empty_ws);
    assert_eq!(
        empty_ws.cache_key,
        overview_empty_state_cache_key(&empty_ws_spec, 1)
    );
    assert!(
        engine.glyph_atlas().rasterized() >= atlas_after_label,
        "shared atlas rasterized count must advance monotonically"
    );

    // Non-empty query renders no-matches state with distinct cache key and geometry.
    let no_match_spec = OverviewEmptyStateSpec {
        query: "nonexistent-window-query-that-should-ellipsize-cleanly-inside-pill".to_owned(),
        workspace: 3,
        max_width: OVERVIEW_EMPTY_STATE_MIN_WIDTH,
        ..OverviewEmptyStateSpec::default()
    };
    let no_match = engine.compile_overview_hud(OverviewHudSpec::EmptyState(&no_match_spec), theme);
    assert!(!no_match.instances.is_empty());
    assert_eq!(no_match.width, OVERVIEW_EMPTY_STATE_MIN_WIDTH);
    assert_ne!(no_match.cache_key, empty_ws.cache_key);

    assert_clipped(
        &no_match.instances,
        (no_match.width, no_match.height),
        "empty-state instance",
    );
    assert_empty_cache(&mut engine, &tokens, &empty_ws_spec, &empty_ws);

    // Domain separation: filter bar and empty state keys never collide.
    let filter_key = overview_filter_bar_cache_key(
        &OverviewFilterBarSpec {
            query: String::new(),
            matched_count: 0,
            total_count: 0,
            ghost_count: 0,
            workspace: 3,
            max_width: 350,
            ..OverviewFilterBarSpec::default()
        },
        1,
    );
    assert_ne!(filter_key, empty_ws.cache_key);

    // Width clamp bounds.
    assert_eq!(
        quantize_empty_state_width(120),
        OVERVIEW_EMPTY_STATE_MIN_WIDTH
    );
    assert!(quantize_empty_state_width(999) <= OVERVIEW_EMPTY_STATE_MAX_WIDTH);
}

fn assert_empty_dimensions(empty_ws: &CompiledOverviewHud) {
    assert_eq!(empty_ws.width, 344);
    assert_eq!(empty_ws.width, quantize_empty_state_width(350));
    assert_eq!(empty_ws.height, OVERVIEW_EMPTY_STATE_HEIGHT);
}

fn assert_empty_cache(
    engine: &mut SsdEngine,
    tokens: &SemanticTokens,
    empty_ws_spec: &OverviewEmptyStateSpec,
    empty_ws: &CompiledOverviewHud,
) {
    // Cache hit on same bucket & invalidation on workspace / theme revision changes.
    let mut same_bucket = empty_ws_spec.clone();
    same_bucket.max_width = 359; // still quantizes to 344
    assert_eq!(
        engine
            .compile_overview_hud(
                OverviewHudSpec::EmptyState(&same_bucket),
                ThemeRef::new(tokens, 1)
            )
            .cache_key,
        empty_ws.cache_key
    );

    let mut other_ws = empty_ws_spec.clone();
    other_ws.workspace = 4;
    assert_ne!(
        engine
            .compile_overview_hud(
                OverviewHudSpec::EmptyState(&other_ws),
                ThemeRef::new(tokens, 1)
            )
            .cache_key,
        empty_ws.cache_key
    );

    assert_ne!(
        engine
            .compile_overview_hud(
                OverviewHudSpec::EmptyState(empty_ws_spec),
                ThemeRef::new(tokens, 2)
            )
            .cache_key,
        empty_ws.cache_key
    );
}

#[test]
fn overview_target_strip_compiles_distinct_states_and_quantizes_width() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);

    let idle = OverviewTargetStripSpec {
        title: "Firefox".to_owned(),
        app_id: "org.mozilla.firefox".to_owned(),
        origin_badge: Some("WS 1".to_owned()),
        stashed: false,
        revealing: None,
        notice: None,
        launch_failure: None,
        stash_restore: None,
        shortcuts: OverviewTargetShortcuts::default(),
        max_width: 450,
    };
    let idle_c = engine.compile_overview_hud(
        OverviewHudSpec::TargetStrip(&idle),
        ThemeRef::new(&tokens, 1),
    );
    assert!(!idle_c.instances.is_empty());
    assert_eq!(idle_c.height, OVERVIEW_TARGET_STRIP_HEIGHT);
    assert_eq!(idle_c.width, quantize_target_strip_width(450));
    assert_eq!(target_strip_display_title(&idle), "Firefox");
    assert_eq!(
        target_strip_action_label(&idle),
        "Mod+S Stash · Mod+W Close"
    );

    let reveal_close = OverviewTargetStripSpec {
        revealing: Some(kylver_core::OverviewTargetAction::Close),
        ..idle.clone()
    };
    let reveal_stash = OverviewTargetStripSpec {
        stashed: true,
        revealing: Some(kylver_core::OverviewTargetAction::Stash),
        ..idle.clone()
    };
    let close_c = engine.compile_overview_hud(
        OverviewHudSpec::TargetStrip(&reveal_close),
        ThemeRef::new(&tokens, 1),
    );
    let stash_c = engine.compile_overview_hud(
        OverviewHudSpec::TargetStrip(&reveal_stash),
        ThemeRef::new(&tokens, 1),
    );
    assert_ne!(idle_c.cache_key, close_c.cache_key);
    assert_ne!(close_c.cache_key, stash_c.cache_key);
    assert_eq!(
        target_strip_action_label(&reveal_close),
        "Revealing · Press again to close"
    );
    assert_eq!(
        target_strip_action_label(&reveal_stash),
        "Revealing · Press again to unstash"
    );

    assert_untitled_and_quantized_target_strip();
}

fn assert_untitled_and_quantized_target_strip() {
    let untitled = OverviewTargetStripSpec {
        title: "  ".to_owned(),
        app_id: "foot".to_owned(),
        ..OverviewTargetStripSpec::default()
    };
    assert_eq!(
        (
            target_strip_display_title(&untitled),
            target_strip_display_title(&OverviewTargetStripSpec::default()),
            quantize_target_strip_width(100),
            quantize_target_strip_width(1200) <= OVERVIEW_TARGET_STRIP_MAX_WIDTH,
        ),
        ("foot", "Untitled", OVERVIEW_TARGET_STRIP_MIN_WIDTH, true)
    );
}

#[test]
fn overview_target_strip_compiles_selection_notices_with_distinct_keys() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);

    let idle = OverviewTargetStripSpec {
        title: "GIMP".to_owned(),
        app_id: "gimp".to_owned(),
        origin_badge: Some("WS 1".to_owned()),
        stashed: false,
        revealing: None,
        notice: None,
        launch_failure: None,
        stash_restore: None,
        shortcuts: OverviewTargetShortcuts::default(),
        max_width: 450,
    };
    let closed_notice = OverviewTargetStripSpec {
        origin_badge: Some("CLOSED".to_owned()),
        notice: Some(kylver_core::OverviewSelectionNoticeKind::WindowClosed),
        ..idle.clone()
    };
    let changed_notice = OverviewTargetStripSpec {
        origin_badge: Some("CHANGED".to_owned()),
        notice: Some(kylver_core::OverviewSelectionNoticeKind::SelectionChanged),
        ..idle.clone()
    };
    let idle_c = engine.compile_overview_hud(
        OverviewHudSpec::TargetStrip(&idle),
        ThemeRef::new(&tokens, 1),
    );
    let closed_c = engine.compile_overview_hud(
        OverviewHudSpec::TargetStrip(&closed_notice),
        ThemeRef::new(&tokens, 1),
    );
    let changed_c = engine.compile_overview_hud(
        OverviewHudSpec::TargetStrip(&changed_notice),
        ThemeRef::new(&tokens, 1),
    );
    let keys = std::collections::BTreeSet::from([
        idle_c.cache_key,
        closed_c.cache_key,
        changed_c.cache_key,
    ]);
    assert_eq!(keys.len(), 3);
    assert_eq!(
        (
            target_strip_action_label(&closed_notice).as_ref(),
            target_strip_action_label(&changed_notice).as_ref(),
        ),
        (
            "Window closed · Choose again",
            "Match changed · Choose again",
        )
    );
}

fn assert_failure_buttons(compiled: &CompiledOverviewHud) {
    assert_eq!(compiled.height, OVERVIEW_STASH_TARGET_STRIP_HEIGHT);
    let retry = compiled.retry_button_rect.expect("retry button rect");
    let edit = compiled
        .edit_search_button_rect
        .expect("edit search button rect");
    assert!(
        retry.width > 0.0
            && retry.height > 0.0
            && edit.width > 0.0
            && edit.height > 0.0
            && retry.x + retry.width <= edit.x + 0.5
            && edit.x + edit.width <= compiled.width as f32 + 0.5
    );
}

#[test]
fn overview_target_strip_compiles_launch_failure_buttons_and_hover_keys() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);

    let spec = OverviewTargetStripSpec {
        title: "Failed to launch GIMP".to_owned(),
        app_id: "org.gimp.GIMP".to_owned(),
        origin_badge: Some("FAILED".to_owned()),
        launch_failure: Some(OverviewLaunchFailureInfo {
            error: "executable `/nonexistent/gimp` was not found".to_owned(),
            hovered_action: None,
        }),
        max_width: 640,
        ..OverviewTargetStripSpec::default()
    };
    let compiled = engine.compile_overview_hud(
        OverviewHudSpec::TargetStrip(&spec),
        ThemeRef::new(&tokens, 1),
    );
    assert_failure_buttons(&compiled);

    let retry_hover = OverviewTargetStripSpec {
        launch_failure: Some(OverviewLaunchFailureInfo {
            error: "executable `/nonexistent/gimp` was not found".to_owned(),
            hovered_action: Some(OverviewLaunchFailureAction::Retry),
        }),
        ..spec
    };
    let retry_hover_c = engine.compile_overview_hud(
        OverviewHudSpec::TargetStrip(&retry_hover),
        ThemeRef::new(&tokens, 1),
    );
    assert_ne!(compiled.cache_key, retry_hover_c.cache_key);
}
