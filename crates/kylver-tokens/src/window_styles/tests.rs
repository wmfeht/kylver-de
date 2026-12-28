// SPDX-License-Identifier: MIT

use super::*;
use crate::color::Rgba;
use crate::loader::ThemeOverride;
use crate::presets::kylver;
use crate::tokens::SemanticTokens;

#[test]
fn arctic_dusk_defaults_match_specification() {
    let tokens = SemanticTokens::dark_default();

    let at_rest = resolve_window_style(WindowStyleState::AtRest, &tokens);
    assert!(at_rest.border.enabled);
    assert_eq!(at_rest.border.thickness, 2.0);
    assert_eq!(
        at_rest.border.color_ref,
        StyleColorRef::token("border.subtle")
    );
    assert_eq!(at_rest.border.color, tokens.border.subtle);
    assert!(!at_rest.glow_enabled);
    assert!(at_rest.shadow_enabled);
    assert_eq!(at_rest.shadows.len(), 1);
    assert!((at_rest.shadows[0].opacity - 0.38).abs() < 1e-4);
    assert_eq!(at_rest.shadows[0].blur, 20.0);
    assert_eq!(at_rest.shadows[0].offset_y, 8.0);
    assert_eq!(at_rest.overview_subtitle(), "2 px · Subtle");

    let focused = resolve_window_style(WindowStyleState::Focused, &tokens);
    assert_eq!(focused.border.thickness, 2.0);
    assert_eq!(
        focused.border.color_ref,
        StyleColorRef::token("border.accent")
    );
    assert!(focused.glow_enabled);
    assert_eq!(focused.glows.len(), 2);
    assert_eq!(focused.glows[0].placement, GlowPlacement::Outer);
    assert!((focused.glows[0].opacity - 0.26).abs() < 1e-4);
    assert_eq!(focused.glows[0].blur, 18.0);
    assert_eq!(focused.glows[0].spread, 1.0);
    assert_eq!(focused.glows[1].placement, GlowPlacement::Inner);
    assert!((focused.glows[1].opacity - 0.14).abs() < 1e-4);
    assert_eq!(focused.glows[1].blur, 4.0);

    let dragging = resolve_window_style(WindowStyleState::Dragging, &tokens);
    assert_eq!(dragging.border.thickness, 3.0);
    assert_eq!(
        dragging.border.color_ref,
        StyleColorRef::token("text.warning")
    );
    assert!(dragging.glow_enabled);
    assert_eq!(dragging.glows.len(), 1);
    assert!((dragging.glows[0].opacity - 0.32).abs() < 1e-4);
    assert_eq!(dragging.glows[0].blur, 22.0);
    assert_eq!(dragging.glows[0].spread, 2.0);
    assert!((dragging.shadows[0].opacity - 0.55).abs() < 1e-4);
    assert_eq!(dragging.shadows[0].blur, 32.0);
    assert_eq!(dragging.shadows[0].offset_y, 16.0);
    assert_eq!(dragging.shadows[0].spread, 2.0);

    let moving = resolve_window_style(WindowStyleState::Moving, &tokens);
    assert_eq!(moving.border.thickness, 1.0);
    assert_eq!(moving.border.color_ref, StyleColorRef::token("text.muted"));
    assert!(!moving.glow_enabled);
    assert!((moving.shadows[0].opacity - 0.24).abs() < 1e-4);
    assert_eq!(moving.shadows[0].blur, 10.0);
    assert_eq!(moving.shadows[0].offset_y, 4.0);
}

#[test]
fn state_priority_dragging_over_moving_over_focused_over_at_rest() {
    assert_eq!(
        WindowStyleState::from_flags(true, true, true),
        WindowStyleState::Dragging
    );
    assert_eq!(
        WindowStyleState::from_flags(false, true, true),
        WindowStyleState::Moving
    );
    assert_eq!(
        WindowStyleState::from_flags(false, false, true),
        WindowStyleState::Focused
    );
    assert_eq!(
        WindowStyleState::from_flags(false, false, false),
        WindowStyleState::AtRest
    );
}

#[test]
fn use_at_rest_inherits_at_rest_edits_and_preserves_dormant_state_edits() {
    let mut tokens = SemanticTokens::dark_default();
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::AtRest)
        .border = Some(BorderStyleOverride {
        thickness: Some(4.0),
        ..BorderStyleOverride::default()
    });
    let dragging = tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Dragging);
    dragging.border = Some(BorderStyleOverride {
        color: Some(StyleColorRef::Hex(Rgba::from_rgb8(0xc5, 0xa3, 0xff))),
        ..BorderStyleOverride::default()
    });
    dragging.use_at_rest = Some(true);

    let linked = resolve_window_style(WindowStyleState::Dragging, &tokens);
    assert!(linked.inherited_from_at_rest);
    assert_eq!(linked.border.thickness, 4.0);
    assert!(!linked.glow_enabled);

    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Dragging)
        .use_at_rest = Some(false);
    let unlinked = resolve_window_style(WindowStyleState::Dragging, &tokens);
    assert!(!unlinked.inherited_from_at_rest);
    assert_eq!(
        unlinked.border.color_ref,
        StyleColorRef::Hex(Rgba::from_rgb8(0xc5, 0xa3, 0xff))
    );
    assert_eq!(unlinked.border.thickness, 3.0);
    assert!(unlinked.glow_enabled);
}

#[test]
fn toml_excerpt_parses_token_and_hex_colors_and_outer_glow_shorthand() {
    let raw = r##"
window_styles.moving.use_at_rest = true
window_styles.dragging.border.color = { token = "border.accent" }
window_styles.focused.glow.outer.color = "#C5A3FF"
"##;
    let ov = ThemeOverride::from_toml_str(raw).expect("parse proposal toml excerpt");
    let mut tokens = SemanticTokens::dark_default();
    ov.apply_to(&mut tokens);

    let moving = resolve_window_style(WindowStyleState::Moving, &tokens);
    assert!(moving.inherited_from_at_rest);
    assert_eq!(moving.border.thickness, 2.0);

    let dragging = resolve_window_style(WindowStyleState::Dragging, &tokens);
    assert_eq!(dragging.border.color, tokens.border.accent);
    assert_eq!(dragging.glows[0].color, tokens.text.warning);

    let focused = resolve_window_style(WindowStyleState::Focused, &tokens);
    assert_eq!(focused.glows[0].color, Rgba::from_rgb8(0xc5, 0xa3, 0xff));
    assert_eq!(focused.glows[1].color, tokens.border.accent);
}

#[test]
fn missing_token_retains_reference_warns_and_falls_back() {
    let mut tokens = kylver();
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Dragging)
        .border = Some(BorderStyleOverride {
        color: Some(StyleColorRef::token("border.nonexistent")),
        ..BorderStyleOverride::default()
    });

    let resolved = resolve_window_style(WindowStyleState::Dragging, &tokens);
    assert_eq!(
        resolved.border.color_ref,
        StyleColorRef::token("border.nonexistent")
    );
    assert_eq!(resolved.border.color, tokens.text.warning);
    assert_eq!(
        resolved.missing_tokens,
        vec!["border.nonexistent".to_owned()]
    );
}

#[test]
fn border_edges_single_edge_roundtrips_resolves_and_resets() {
    let mut tokens = crate::SemanticTokens::dark_default();
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused)
        .border = Some(BorderStyleOverride {
        edges: Some(BorderEdges::Bottom),
        ..BorderStyleOverride::default()
    });

    let resolved = resolve_window_style(WindowStyleState::Focused, &tokens);
    assert_eq!(resolved.border.edges, BorderEdges::Bottom);
    assert_eq!(resolved.border.edges.widths(2.0), [0.0, 0.0, 2.0, 0.0]);
    assert_eq!(resolved.overview_subtitle(), "2 px Bottom · Accent");
    assert_eq!(
        tokens
            .window_styles
            .overridden_fields(WindowStyleState::Focused),
        vec![WindowStyleField::BorderEdges]
    );

    let toml_str = toml::to_string(&tokens.window_styles.overrides).expect("serialize overrides");
    assert!(toml_str.contains("edges = \"bottom\""));
    let parsed: WindowStylesOverride = toml::from_str(&toml_str).expect("deserialize overrides");
    assert_eq!(parsed, tokens.window_styles.overrides);

    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused)
        .reset_field(WindowStyleField::BorderEdges);
    assert!(tokens.window_styles.overrides.is_empty());
}
