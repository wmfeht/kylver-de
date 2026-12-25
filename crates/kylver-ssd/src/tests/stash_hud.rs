// SPDX-License-Identifier: MIT

use super::*;

fn assert_stash_chip_contained(compiled: &CompiledOverviewHud) {
    let chip = compiled
        .stash_button_rect
        .expect("stash button rect exposed");
    assert!(chip.width > 0.0 && chip.height > 0.0);
    assert!(chip.x >= 0.0 && chip.y >= 0.0);
    assert!(chip.x + chip.width <= compiled.width as f32 + 0.5);
    assert!(chip.y + chip.height <= compiled.height as f32 + 0.5);
    assert_clipped(
        &compiled.instances,
        (compiled.width, compiled.height),
        "stash filter bar instance",
    );
}

#[test]
fn overview_filter_bar_exposes_stash_control_rect_with_distinct_states() {
    let tokens = SemanticTokens::dark_default();
    let theme = ThemeRef::new(&tokens, 1);
    let mut engine = SsdEngine::new(&tokens, 1);

    let zero = OverviewFilterBarSpec {
        stash_count: 0,
        max_width: 480,
        ..OverviewFilterBarSpec::default()
    };
    let two = OverviewFilterBarSpec {
        stash_count: 2,
        ..zero.clone()
    };
    let active = OverviewFilterBarSpec {
        stash_only: true,
        ..two.clone()
    };
    let hovered = OverviewFilterBarSpec {
        stash_hovered: true,
        ..two.clone()
    };

    let compiled_zero = engine.compile_overview_hud(OverviewHudSpec::FilterBar(&zero), theme);
    let compiled_two = engine.compile_overview_hud(OverviewHudSpec::FilterBar(&two), theme);
    let compiled_active = engine.compile_overview_hud(OverviewHudSpec::FilterBar(&active), theme);
    let compiled_hovered = engine.compile_overview_hud(OverviewHudSpec::FilterBar(&hovered), theme);

    for compiled in [
        &compiled_zero,
        &compiled_two,
        &compiled_active,
        &compiled_hovered,
    ] {
        assert_stash_chip_contained(compiled);
    }
    let keys = std::collections::BTreeSet::from([
        compiled_zero.cache_key,
        compiled_two.cache_key,
        compiled_active.cache_key,
        compiled_hovered.cache_key,
    ]);
    assert_eq!(keys.len(), 4);
}

#[test]
fn overview_empty_state_separates_stash_and_workspace_variants() {
    let tokens = SemanticTokens::dark_default();
    let theme = ThemeRef::new(&tokens, 1);
    let mut engine = SsdEngine::new(&tokens, 1);

    let empty_ws = engine.compile_overview_hud(
        OverviewHudSpec::EmptyState(&OverviewEmptyStateSpec::default()),
        theme,
    );
    let empty_stash = engine.compile_overview_hud(
        OverviewHudSpec::EmptyState(&OverviewEmptyStateSpec {
            stash_only: true,
            ..OverviewEmptyStateSpec::default()
        }),
        theme,
    );
    let empty_stash_query = engine.compile_overview_hud(
        OverviewHudSpec::EmptyState(&OverviewEmptyStateSpec {
            query: "notes".to_owned(),
            stash_only: true,
            ..OverviewEmptyStateSpec::default()
        }),
        theme,
    );
    let keys = std::collections::BTreeSet::from([
        empty_ws.cache_key,
        empty_stash.cache_key,
        empty_stash_query.cache_key,
    ]);
    assert_eq!(keys.len(), 3);
}
