// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::StashSuspendState;

#[test]
fn overview_section_header_and_empty_hint_compile_cache_quantize_and_invalidate() {
    let tokens = SemanticTokens::dark_default();
    let look = KylverLook::from_tokens(&tokens);
    let mut engine = SsdEngine::new(&tokens, 1);

    let atlas_ptr = std::ptr::from_ref(engine.glyph_atlas());
    let base_spec = OverviewSectionHeaderSpec {
        label: "WORKSPACE 1 · DP-1".to_owned(),
        badge: Some("ACTIVE".to_owned()),
        width: 811, // quantizes to 800
        accent: true,
        is_empty_placeholder: false,
    };

    let first = engine.compile_overview_section(
        OverviewSectionSpec::Header(&base_spec),
        ThemeRef::new(&tokens, 1),
    );
    assert!(!first.instances.is_empty());
    assert_header_dimensions(&first);
    assert_eq!(
        first.cache_key,
        overview_section_header_cache_key(&base_spec, 1)
    );
    assert_eq!(std::ptr::from_ref(engine.glyph_atlas()), atlas_ptr);
    assert!(engine.glyph_atlas().rasterized() > 0);

    assert_hairline(&first);

    // Width jitter within the same 16px bucket hits the compiled cache with 0 extra entries.
    let mut jittered = base_spec.clone();
    jittered.width = 815; // still quantizes to 800
    let second = engine.compile_overview_section(
        OverviewSectionSpec::Header(&jittered),
        ThemeRef::new(&tokens, 1),
    );
    assert_eq!(second.cache_key, first.cache_key);
    assert_eq!(second.width, first.width);
    assert_eq!(engine.label_compiler.section_cache_len(), 1);

    // Non-accent variant produces distinct key and omits accent label tint.
    let mut muted_spec = base_spec.clone();
    muted_spec.accent = false;
    muted_spec.badge = None;
    let muted = engine.compile_overview_section(
        OverviewSectionSpec::Header(&muted_spec),
        ThemeRef::new(&tokens, 1),
    );
    assert_ne!(muted.cache_key, first.cache_key);
    let accent_rgba = look.text_accent.premul_srgb(1.0);
    let has_accent = |instances: &[rune::render::Instance]| {
        instances.iter().any(|inst| {
            (inst.fill[0] - accent_rgba[0]).abs() < 1e-3
                && (inst.fill[1] - accent_rgba[1]).abs() < 1e-3
                && (inst.fill[2] - accent_rgba[2]).abs() < 1e-3
        })
    };
    assert!(has_accent(&first.instances));
    assert!(!has_accent(&muted.instances));

    // Theme revision bump invalidates cache key and clears stale cache entries.
    let rev2 = engine.compile_overview_section(
        OverviewSectionSpec::Header(&base_spec),
        ThemeRef::new(&tokens, 2),
    );
    assert_ne!(rev2.cache_key, first.cache_key);

    assert_empty_hints(&mut engine, &tokens, rev2.cache_key);
    assert_section_bounds();
}

fn assert_empty_hints(engine: &mut SsdEngine, tokens: &SemanticTokens, header_key: u64) {
    let hint = engine.compile_overview_section(
        OverviewSectionSpec::EmptyHint {
            width: 811,
            kind: OverviewEmptyHintKind::Workspace,
        },
        ThemeRef::new(tokens, 2),
    );
    assert!(!hint.instances.is_empty());
    assert_hint_dimensions(&hint);
    assert_eq!(
        hint.cache_key,
        overview_empty_workspace_hint_cache_key(811, 2)
    );
    assert_ne!(hint.cache_key, header_key);

    let preview_hint = engine.compile_overview_section(
        OverviewSectionSpec::EmptyHint {
            width: 811,
            kind: OverviewEmptyHintKind::Preview,
        },
        ThemeRef::new(tokens, 2),
    );
    assert!(!preview_hint.instances.is_empty());
    assert_hint_dimensions(&preview_hint);
    assert_eq!(
        preview_hint.cache_key,
        overview_empty_hint_cache_key(811, OverviewEmptyHintKind::Preview, 2)
    );
    assert_ne!(preview_hint.cache_key, hint.cache_key);
    assert_ne!(preview_hint.cache_key, header_key);
}

fn assert_header_dimensions(first: &CompiledOverviewSectionHeader) {
    assert_eq!(first.width, 800);
    assert_eq!(first.width, quantize_section_header_width(811));
    assert_eq!(first.height, OVERVIEW_SECTION_HEADER_HEIGHT);
}

fn assert_hairline(first: &CompiledOverviewSectionHeader) {
    // Must emit a 1px horizontal hairline rule stretching toward the right edge.
    assert!(
        first.instances.iter().any(|inst| {
            inst.params[1] == KIND_RECT && (inst.rect[3] - 1.0).abs() < 0.25 && inst.rect[2] > 100.0
        }),
        "section header must emit a 1px trailing horizontal hairline rule"
    );
}

fn assert_hint_dimensions(hint: &CompiledOverviewSectionHeader) {
    assert_eq!(hint.width, 800);
    assert_eq!(hint.height, OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT);
}

fn assert_section_bounds() {
    // Width clamp bounds.
    assert_eq!(
        quantize_section_header_width(40),
        OVERVIEW_SECTION_MIN_WIDTH
    );
    assert_eq!(
        quantize_section_header_width(4000),
        OVERVIEW_SECTION_MAX_WIDTH
    );
}

#[test]
fn overview_card_frame_shares_cache_key_across_cards_and_renders_stash_badges() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);

    let normal = OverviewCardFrameSpec {
        cell_size: 260,
        selected: false,
        hovered: false,
        stashed: false,
        protected: false,
        suspend_state: StashSuspendState::Active,
    };
    let c1 = engine.compile_overview_card_frame(&normal, ThemeRef::new(&tokens, 1));
    assert_frame_size(&c1);
    assert_eq!(c1.cache_key, overview_card_frame_cache_key(&normal, 1));

    // Identical visual variant (even with a different suspend_state when `!stashed`) shares
    // ONE compiled surface and hits cache cleanly.
    let normal_dup = OverviewCardFrameSpec {
        suspend_state: StashSuspendState::ProcessFrozen,
        ..normal
    };
    let c1_dup = engine.compile_overview_card_frame(&normal_dup, ThemeRef::new(&tokens, 1));
    assert_eq!(c1_dup.cache_key, c1.cache_key);
    assert_eq!(engine.label_compiler.card_frame_cache_len(), 1);

    // Selected and hovered variants produce distinct keys.
    let selected = OverviewCardFrameSpec {
        selected: true,
        ..normal
    };
    let hovered = OverviewCardFrameSpec {
        hovered: true,
        ..normal
    };
    let c_sel = engine.compile_overview_card_frame(&selected, ThemeRef::new(&tokens, 1));
    let c_hov = engine.compile_overview_card_frame(&hovered, ThemeRef::new(&tokens, 1));
    assert_variant_keys(c1.cache_key, c_sel.cache_key, c_hov.cache_key);

    // Stashed variants emit subtle bottom accent bars with distinct cache keys for Frozen vs
    // Suspended vs Active (while unoccluded text status badges render in the label pill).
    let frozen = OverviewCardFrameSpec {
        stashed: true,
        suspend_state: StashSuspendState::ProcessFrozen,
        ..normal
    };
    let suspended = OverviewCardFrameSpec {
        stashed: true,
        suspend_state: StashSuspendState::WaylandSuspended,
        ..normal
    };
    let exempt = OverviewCardFrameSpec {
        stashed: true,
        suspend_state: StashSuspendState::StashedExempt,
        ..normal
    };
    let c_frozen = engine.compile_overview_card_frame(&frozen, ThemeRef::new(&tokens, 1));
    let c_suspended = engine.compile_overview_card_frame(&suspended, ThemeRef::new(&tokens, 1));
    let c_exempt = engine.compile_overview_card_frame(&exempt, ThemeRef::new(&tokens, 1));

    assert_stash_bars(&c1, &c_frozen, &c_suspended, &c_exempt);
    assert_ne!(c_frozen.cache_key, c_suspended.cache_key);
    assert_ne!(c_frozen.cache_key, c_exempt.cache_key);
    assert_ne!(c_suspended.cache_key, c_exempt.cache_key);

    // Theme revision invalidates cache key.
    let rev2 = engine.compile_overview_card_frame(&normal, ThemeRef::new(&tokens, 2));
    assert_ne!(rev2.cache_key, c1.cache_key);

    assert_card_bounds();
}

fn assert_frame_size(c1: &CompiledOverviewCardFrame) {
    assert_eq!(c1.width, 260);
    assert_eq!(c1.height, 260);
    assert!(!c1.instances.is_empty());
}

fn assert_stash_bars(
    c1: &CompiledOverviewCardFrame,
    c_frozen: &CompiledOverviewCardFrame,
    c_suspended: &CompiledOverviewCardFrame,
    c_exempt: &CompiledOverviewCardFrame,
) {
    assert!(c_frozen.instances.len() > c1.instances.len());
    assert!(c_suspended.instances.len() > c1.instances.len());
    assert!(c_exempt.instances.len() > c1.instances.len());
}

fn assert_card_bounds() {
    // Size clamp bounds.
    assert_eq!(normalize_card_frame_size(0), DEFAULT_OVERVIEW_CARD_SIZE);
    assert_eq!(normalize_card_frame_size(50), MIN_OVERVIEW_CARD_SIZE);
    assert_eq!(normalize_card_frame_size(999), MAX_OVERVIEW_CARD_SIZE);
}

fn assert_variant_keys(base: u64, selected: u64, hovered: u64) {
    assert_ne!(selected, base);
    assert_ne!(hovered, base);
    assert_ne!(selected, hovered);
}

#[test]
fn overview_ghost_card_compiles_caches_invalidates_and_toggles_external_icon() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);

    let fallback_spec = OverviewGhostCardSpec {
        cell_size: 260,
        app_id: "org.mozilla.firefox".to_owned(),
        icon_name: "firefox".to_owned(),
        name: "Firefox".to_owned(),
        selected: false,
        hovered: false,
        has_external_icon_texture: false,
    };
    let c1 = engine.compile_overview_ghost_card(&fallback_spec, ThemeRef::new(&tokens, 1));
    assert_ghost_size(&c1);
    assert_eq!(
        c1.cache_key,
        overview_ghost_card_cache_key(&fallback_spec, 1)
    );
    assert!(
        engine.glyph_atlas().rasterized() > 0 && !engine.glyph_atlas().data.is_empty(),
        "ghost card must rasterize + Launch text and fallback icon into shared atlas"
    );
    assert_eq!(engine.label_compiler.ghost_card_cache_len(), 1);

    // Exact repeat hits CPU instance cache without growing cache size.
    let c1_hit = engine.compile_overview_ghost_card(&fallback_spec, ThemeRef::new(&tokens, 1));
    assert_eq!(c1_hit.cache_key, c1.cache_key);
    assert_eq!(c1_hit.instances.len(), c1.instances.len());
    assert_eq!(engine.label_compiler.ghost_card_cache_len(), 1);

    // Selected and hovered produce distinct cache keys.
    let selected_spec = OverviewGhostCardSpec {
        selected: true,
        ..fallback_spec.clone()
    };
    let hovered_spec = OverviewGhostCardSpec {
        hovered: true,
        ..fallback_spec.clone()
    };
    let c_sel = engine.compile_overview_ghost_card(&selected_spec, ThemeRef::new(&tokens, 1));
    let c_hov = engine.compile_overview_ghost_card(&hovered_spec, ThemeRef::new(&tokens, 1));
    assert_variant_keys(c1.cache_key, c_sel.cache_key, c_hov.cache_key);

    // External PNG icon toggle omits the fallback icon tile -> distinct cache key & fewer instances.
    let external_spec = OverviewGhostCardSpec {
        has_external_icon_texture: true,
        ..fallback_spec.clone()
    };
    let c_ext = engine.compile_overview_ghost_card(&external_spec, ThemeRef::new(&tokens, 1));
    assert_ne!(c_ext.cache_key, c1.cache_key);
    assert!(
        c_ext.instances.len() < c1.instances.len(),
        "has_external_icon_texture=true ({}) must omit fallback icon instances ({})",
        c_ext.instances.len(),
        c1.instances.len()
    );

    // Different apps with external PNG textures share a single ghost frame cache key!
    let other_external = OverviewGhostCardSpec {
        app_id: "org.gimp.GIMP".to_owned(),
        icon_name: "gimp".to_owned(),
        name: "GIMP".to_owned(),
        ..external_spec.clone()
    };
    let c_ext_other =
        engine.compile_overview_ghost_card(&other_external, ThemeRef::new(&tokens, 1));
    assert_eq!(c_ext_other.cache_key, c_ext.cache_key);

    // Theme revision bump invalidates cache key and clears stale entries.
    let rev2 = engine.compile_overview_ghost_card(&fallback_spec, ThemeRef::new(&tokens, 2));
    assert_ne!(rev2.cache_key, c1.cache_key);
    assert_eq!(engine.label_compiler.ghost_card_cache_len(), 1);
}

fn assert_ghost_size(c1: &CompiledOverviewGhostCard) {
    assert_eq!(c1.width, 260);
    assert_eq!(c1.height, 260);
    assert!(!c1.instances.is_empty());
}
