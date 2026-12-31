// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::StashSuspendState;

#[test]
fn overview_filter_bar_ghost_launch_badge_and_label_origin_badge_compile_cleanly() {
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let mut engine = SsdEngine::new(&tokens, 1);

    assert_launch_badges(&mut engine, &tokens, &look);
    assert_label_badges(&mut engine, &tokens);
}

fn badge_filter_spec(
    matched_count: usize,
    ghost_count: usize,
    selected_action: Option<OverviewSelectedAction>,
) -> OverviewFilterBarSpec {
    OverviewFilterBarSpec {
        query: "gimp".to_owned(),
        matched_count,
        total_count: 5,
        ghost_count,
        selected_action,
        workspace: 1,
        max_width: 400,
        ..OverviewFilterBarSpec::default()
    }
}

fn assert_badge_labels() {
    let cases = [
        (0, 2, "Launch · 2"),
        (1, 1, "1 app · 1 window"),
        (2, 2, "2 apps · 2 windows"),
        (2, 1, "1 app · 2 windows"),
        (1, 2, "2 apps · 1 window"),
        (2, 0, "2 / 5"),
        (0, 0, "0 / 5"),
    ];
    for (matched, ghosts, expected) in cases {
        let spec = badge_filter_spec(matched, ghosts, None);
        assert_eq!(filter_bar_match_count_label(&spec), expected);
    }

    let action_cases = [
        (
            Some(OverviewSelectedAction::Launch("GIMP".to_owned())),
            Some("Launch GIMP"),
        ),
        (
            Some(OverviewSelectedAction::Switch("Firefox".to_owned())),
            Some("Switch to Firefox"),
        ),
        (
            Some(OverviewSelectedAction::Restore {
                target: "Notes".to_owned(),
                destination: None,
            }),
            Some("Restore Notes"),
        ),
        (
            Some(OverviewSelectedAction::Restore {
                target: "Firefox".to_owned(),
                destination: Some("WS 1".to_owned()),
            }),
            Some("Restore Firefox to WS 1"),
        ),
        (
            Some(OverviewSelectedAction::Restore {
                target: "Firefox".to_owned(),
                destination: Some("DP-1 · WS 2".to_owned()),
            }),
            Some("Restore Firefox to DP-1 · WS 2"),
        ),
        (
            Some(OverviewSelectedAction::Restore {
                target: "   ".to_owned(),
                destination: Some("WS 3".to_owned()),
            }),
            Some("Restore window to WS 3"),
        ),
        (None, None),
    ];
    for (action, expected) in action_cases {
        let spec = badge_filter_spec(1, 1, action);
        assert_eq!(filter_bar_action_label(&spec).as_deref(), expected);
    }
}

fn assert_launch_badges(engine: &mut SsdEngine, tokens: &SemanticTokens, look: &KylverLook) {
    assert_badge_labels();
    let mut compile = |spec: OverviewFilterBarSpec| {
        engine.compile_overview_hud(OverviewHudSpec::FilterBar(&spec), ThemeRef::new(tokens, 1))
    };

    let ghost_only_bar = compile(badge_filter_spec(
        0,
        2,
        Some(OverviewSelectedAction::Launch("GIMP".to_owned())),
    ));
    let mixed_launch_bar = compile(badge_filter_spec(
        1,
        1,
        Some(OverviewSelectedAction::Launch("GIMP".to_owned())),
    ));
    let mixed_switch_bar = compile(badge_filter_spec(
        1,
        1,
        Some(OverviewSelectedAction::Switch("Firefox".to_owned())),
    ));
    let normal_match_bar = compile(badge_filter_spec(2, 0, None));
    let zero_bar = compile(badge_filter_spec(0, 0, None));
    let keys = std::collections::BTreeSet::from([
        ghost_only_bar.cache_key,
        mixed_launch_bar.cache_key,
        mixed_switch_bar.cache_key,
        normal_match_bar.cache_key,
        zero_bar.cache_key,
    ]);
    assert_eq!(keys.len(), 5);
    assert_restore_destination_cache_keys();
    assert_eq!(
        (
            ghost_only_bar.height,
            mixed_switch_bar.height,
            normal_match_bar.height,
        ),
        (
            OVERVIEW_FILTER_BAR_ACTION_HEIGHT,
            OVERVIEW_FILTER_BAR_ACTION_HEIGHT,
            OVERVIEW_FILTER_BAR_HEIGHT,
        )
    );
    assert_launch_badge_colors(
        look,
        (&ghost_only_bar, &mixed_launch_bar, &mixed_switch_bar),
        (&normal_match_bar, &zero_bar),
    );
    assert_long_mixed_action_clipped(engine, tokens);
}

fn assert_restore_destination_cache_keys() {
    let key = |dest: Option<&str>| {
        overview_filter_bar_cache_key(
            &badge_filter_spec(
                1,
                1,
                Some(OverviewSelectedAction::Restore {
                    target: "Firefox".to_owned(),
                    destination: dest.map(str::to_owned),
                }),
            ),
            1,
        )
    };
    let keys =
        std::collections::BTreeSet::from([key(None), key(Some("WS 1")), key(Some("DP-1 · WS 2"))]);
    assert_eq!(keys.len(), 3);
}

fn assert_launch_badge_colors(
    look: &KylverLook,
    launch_and_mixed: (
        &CompiledOverviewHud,
        &CompiledOverviewHud,
        &CompiledOverviewHud,
    ),
    normal_and_zero: (&CompiledOverviewHud, &CompiledOverviewHud),
) {
    let (ghost_only_bar, mixed_launch_bar, mixed_switch_bar) = launch_and_mixed;
    let (normal_match_bar, zero_bar) = normal_and_zero;
    let danger_rgba = look.text_danger.premul_srgb(1.0);
    let accent_fill_rgba = look.kit.alpha(look.accent, 0.18).premul_srgb(1.0);
    assert!(has_color(&zero_bar.instances, danger_rgba));
    assert!(
        !has_color(&ghost_only_bar.instances, danger_rgba)
            && has_color(&ghost_only_bar.instances, accent_fill_rgba),
        "ghost-only filter bar must render accent Launch badge"
    );
    assert!(
        !has_color(&mixed_launch_bar.instances, danger_rgba)
            && has_color(&mixed_launch_bar.instances, accent_fill_rgba),
        "mixed filter bar with Launch selected must render accent Launch styling"
    );
    assert!(
        !has_color(&mixed_switch_bar.instances, danger_rgba)
            && !has_color(&mixed_switch_bar.instances, accent_fill_rgba),
        "mixed filter bar with Switch selected must not render Launch accent fill"
    );
    assert_normal_badge(normal_match_bar, accent_fill_rgba);
}

fn assert_long_mixed_action_clipped(engine: &mut SsdEngine, tokens: &SemanticTokens) {
    let long_action = engine.compile_overview_hud(
        OverviewHudSpec::FilterBar(&OverviewFilterBarSpec {
            query: "gimp".to_owned(),
            matched_count: 1,
            total_count: 5,
            ghost_count: 1,
            selected_action: Some(OverviewSelectedAction::Switch(
                "Extremely Long Browser Window Title That Must Truncate Cleanly".to_owned(),
            )),
            max_width: OVERVIEW_FILTER_BAR_MIN_WIDTH,
            ..OverviewFilterBarSpec::default()
        }),
        ThemeRef::new(tokens, 1),
    );
    assert_clipped(
        &long_action.instances,
        (long_action.width, long_action.height),
        "narrow 320px mixed filter bar with long action label",
    );
}

fn assert_normal_badge(normal_match_bar: &CompiledOverviewHud, accent_fill_rgba: [f32; 4]) {
    assert!(
        !has_color(&normal_match_bar.instances, accent_fill_rgba),
        "normal match bar without ghosts must not use Launch accent pill fill"
    );
}

fn assert_label_badges(engine: &mut SsdEngine, tokens: &SemanticTokens) {
    // WindowLabelSpec::origin_badge and stash_status invalidate cache keys, rasterize cleanly
    // into the shared atlas, and clip strictly inside narrow 160px cells.
    let mut spec = WindowLabelSpec {
        window_id: WindowId(7),
        title: "Firefox".to_owned(),
        app_id: "firefox".to_owned(),
        badge: None,
        origin_badge: None,
        stash_status: None,
        max_width: 260,
        height: DEFAULT_LABEL_HEIGHT,
        selected: false,
        hovered: false,
        protected: false,
        has_external_icon_texture: false,
    };
    let plain_label = engine.compile_window_label(&spec, tokens, 1);
    spec.origin_badge = Some("WS 2 · DP-2".to_owned());
    let tagged_label = engine.compile_window_label(&spec, tokens, 1);
    let rasterized_before_stash = engine.glyph_atlas().rasterized();
    let mut stash = |status| {
        engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(7),
                title: "Very Long Document Window Title Inside Narrow Card".to_owned(),
                app_id: "org.mozilla.firefox".to_owned(),
                badge: Some("Float".to_owned()),
                origin_badge: Some("STASH".to_owned()),
                stash_status: Some(status),
                max_width: 160,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
                protected: false,
                has_external_icon_texture: false,
            },
            tokens,
            1,
        )
    };
    let frozen_label = stash(StashSuspendState::ProcessFrozen);
    let suspended_label = stash(StashSuspendState::WaylandSuspended);
    let active_stash_label = stash(StashSuspendState::StashedExempt);
    assert_ne!(tagged_label.cache_key, plain_label.cache_key);
    assert_stash_keys(&frozen_label, &suspended_label, &active_stash_label);
    assert!(
        tagged_label.instances.len() > plain_label.instances.len(),
        "origin_badge must emit additional Rune instances in the subtitle row"
    );
    assert!(
        engine.glyph_atlas().rasterized() > rasterized_before_stash,
        "label stash_status chips must rasterize glyphs and icons into the shared atlas"
    );
    // Every instance in the narrow 160px pill must stay clipped within pill bounds.
    assert_clipped(
        &frozen_label.instances,
        (frozen_label.width, frozen_label.height),
        "narrow 160px label with origin_badge + stash_status",
    );
}

fn assert_stash_keys(
    frozen_label: &CompiledWindowLabel,
    suspended_label: &CompiledWindowLabel,
    active_stash_label: &CompiledWindowLabel,
) {
    assert_ne!(frozen_label.cache_key, suspended_label.cache_key);
    assert_ne!(frozen_label.cache_key, active_stash_label.cache_key);
    assert_ne!(suspended_label.cache_key, active_stash_label.cache_key);
}
