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

fn stash_strip_spec(info: OverviewStashRestoreInfo, max_width: u32) -> OverviewTargetStripSpec {
    OverviewTargetStripSpec {
        title: "Design Doc".to_owned(),
        app_id: "org.example.doc".to_owned(),
        origin_badge: Some("From DP-2 · WS 2".to_owned()),
        stashed: true,
        stash_restore: Some(info),
        max_width,
        ..OverviewTargetStripSpec::default()
    }
}

fn compile_strip(
    engine: &mut SsdEngine,
    tokens: &SemanticTokens,
    spec: &OverviewTargetStripSpec,
) -> CompiledOverviewHud {
    let compiled =
        engine.compile_overview_hud(OverviewHudSpec::TargetStrip(spec), ThemeRef::new(tokens, 1));
    assert_eq!(compiled.height, OVERVIEW_STASH_TARGET_STRIP_HEIGHT);
    assert!(compiled.width <= OVERVIEW_STASH_TARGET_STRIP_MAX_WIDTH);
    assert_clipped(
        &compiled.instances,
        (compiled.width, compiled.height),
        "stash target strip",
    );
    compiled
}

fn stash_restore_strip_cases() -> [OverviewTargetStripSpec; 4] {
    let normal = stash_strip_spec(
        OverviewStashRestoreInfo {
            here_label: Some("Restore here · A · WS 1".to_owned()),
            origin_label: Some("Original · DP-2 · WS 2".to_owned()),
            ..OverviewStashRestoreInfo::default()
        },
        720,
    );
    let same_dest = stash_strip_spec(
        OverviewStashRestoreInfo {
            here_label: Some("Restore here · WS 1".to_owned()),
            origin_label: Some("Original · WS 1".to_owned()),
            matches_here: true,
            ..OverviewStashRestoreInfo::default()
        },
        720,
    );
    let fallback = stash_strip_spec(
        OverviewStashRestoreInfo {
            here_label: Some("Restore here · A · WS 1".to_owned()),
            origin_label: Some("Original · A · WS 2".to_owned()),
            fallback_note: Some("DP-2 missing · restores to A · WS 2".to_owned()),
            ..OverviewStashRestoreInfo::default()
        },
        720,
    );
    let missing_all = stash_strip_spec(
        OverviewStashRestoreInfo {
            fallback_note: Some("No active output available".to_owned()),
            destination_missing: true,
            ..OverviewStashRestoreInfo::default()
        },
        300,
    );
    [normal, same_dest, fallback, missing_all]
}

#[test]
fn overview_target_strip_renders_stash_restore_variants_and_warning_border() {
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let mut engine = SsdEngine::new(&tokens, 1);
    let specs = stash_restore_strip_cases();
    let compiled = specs
        .each_ref()
        .map(|spec| compile_strip(&mut engine, &tokens, spec));
    let keys: std::collections::BTreeSet<u64> = compiled.iter().map(|c| c.cache_key).collect();
    assert_eq!(keys.len(), 4);

    let labels = specs.each_ref().map(target_strip_action_label);
    assert_eq!(
        labels.each_ref().map(|label| label.as_ref()),
        [
            "Enter / Mod+S Here · Mod+Return Source",
            "Enter / Mod+S Restore · Mod+W Close",
            "Enter / Mod+S Here · Mod+Return Fallback",
            "No destination",
        ]
    );

    let warn_bg = look.kit.c.warning.bg.premul_srgb(1.0);
    let warn_fg = look.text_warning.premul_srgb(1.0);
    assert!(has_color(&compiled[2].instances, warn_bg));
    assert!(has_color(&compiled[2].instances, warn_fg));
    assert!(has_color(&compiled[3].instances, warn_bg));
    assert!(!has_color(&compiled[0].instances, warn_bg));
}

fn strip_with_shortcuts(
    base: OverviewTargetStripSpec,
    stash: Option<&str>,
    close: Option<&str>,
) -> OverviewTargetStripSpec {
    OverviewTargetStripSpec {
        shortcuts: OverviewTargetShortcuts {
            stash: stash.map(str::to_owned),
            close: close.map(str::to_owned),
        },
        ..base
    }
}

#[test]
fn overview_target_strip_renders_custom_and_missing_shortcuts() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);
    let specs = stash_restore_strip_cases();
    let custom_normal = strip_with_shortcuts(specs[0].clone(), Some("Mod+Y"), Some("Ctrl+X"));
    let custom_same = strip_with_shortcuts(specs[1].clone(), Some("Mod+Y"), Some("Ctrl+X"));
    let custom_fallback = strip_with_shortcuts(specs[2].clone(), Some("Mod+Y"), Some("Ctrl+X"));
    let custom_only_close =
        strip_with_shortcuts(OverviewTargetStripSpec::default(), None, Some("Ctrl+X"));
    let custom_only_stash = strip_with_shortcuts(
        OverviewTargetStripSpec {
            stashed: true,
            ..OverviewTargetStripSpec::default()
        },
        Some("Mod+Y"),
        None,
    );
    let custom_missing = strip_with_shortcuts(OverviewTargetStripSpec::default(), None, None);
    let actual = [
        &custom_normal,
        &custom_same,
        &custom_fallback,
        &custom_only_close,
        &custom_only_stash,
        &custom_missing,
    ]
    .map(target_strip_action_label);
    assert_eq!(
        actual.each_ref().map(|label| label.as_ref()),
        [
            "Enter / Mod+Y Here · Mod+Return Source",
            "Enter / Mod+Y Restore · Ctrl+X Close",
            "Enter / Mod+Y Here · Mod+Return Fallback",
            "Ctrl+X Close",
            "Mod+Y Unstash",
            "",
        ]
    );
    assert_ne!(
        overview_target_strip_cache_key(&specs[0], 1),
        overview_target_strip_cache_key(&custom_normal, 1)
    );
    assert_ne!(
        overview_target_strip_cache_key(&specs[1], 1),
        overview_target_strip_cache_key(&custom_same, 1)
    );
    let _ = compile_strip(&mut engine, &tokens, &custom_normal);
    let _ = compile_strip(&mut engine, &tokens, &custom_same);
}
