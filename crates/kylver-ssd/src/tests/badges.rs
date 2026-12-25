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

fn assert_launch_badges(engine: &mut SsdEngine, tokens: &SemanticTokens, look: &KylverLook) {
    // Filter bar with > 0 ghost apps uses accent styling ("Launch · N") both when 0 windows
    // matched AND when weak window matches coexist (matched_count > 0 && ghost_count > 0).
    let mut filter = |matched_count, ghost_count| {
        engine.compile_overview_hud(
            OverviewHudSpec::FilterBar(&OverviewFilterBarSpec {
                query: "gimp".to_owned(),
                matched_count,
                total_count: 5,
                ghost_count,
                workspace: 1,
                max_width: 400,
                ..OverviewFilterBarSpec::default()
            }),
            ThemeRef::new(tokens, 1),
        )
    };
    let ghost_only_bar = filter(0, 2);
    let ghost_with_weak_matches_bar = filter(2, 2);
    let normal_match_bar = filter(2, 0);
    let zero_bar = filter(0, 0);
    assert_ne!(ghost_only_bar.cache_key, zero_bar.cache_key);
    assert_ne!(
        ghost_with_weak_matches_bar.cache_key,
        normal_match_bar.cache_key
    );

    let danger_rgba = look.text_danger.premul_srgb(1.0);
    let accent_fill_rgba = look.kit.alpha(look.accent, 0.18).premul_srgb(1.0);
    assert!(has_color(&zero_bar.instances, danger_rgba));
    assert!(
        !has_color(&ghost_only_bar.instances, danger_rgba)
            && has_color(&ghost_only_bar.instances, accent_fill_rgba),
        "ghost-only filter bar must render accent Launch badge"
    );
    assert!(
        !has_color(&ghost_with_weak_matches_bar.instances, danger_rgba)
            && has_color(&ghost_with_weak_matches_bar.instances, accent_fill_rgba),
        "ghost + weak window matches (matched_count > 0 && ghost_count > 0) must still render accent Launch badge"
    );
    assert_normal_badge(&normal_match_bar, accent_fill_rgba);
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
