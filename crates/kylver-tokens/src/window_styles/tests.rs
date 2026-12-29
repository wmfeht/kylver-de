// SPDX-License-Identifier: MIT

use super::*;
use crate::color::Rgba;
use crate::loader::ThemeOverride;
use crate::presets::kylver;
use crate::tokens::SemanticTokens;

fn assert_close(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1e-4, "{actual} != {expected}");
}

fn verify_arctic_dusk_base_states(tokens: &SemanticTokens) {
    let at_rest = resolve_window_style(WindowStyleState::AtRest, tokens);
    assert_eq!(
        (
            at_rest.border.enabled,
            at_rest.border.thickness,
            &at_rest.border.color_ref,
            at_rest.border.color,
        ),
        (
            true,
            2.0,
            &StyleColorRef::token("border.subtle"),
            tokens.border.subtle,
        )
    );
    assert_eq!(
        (
            at_rest.glow_enabled,
            at_rest.shadow_enabled,
            at_rest.shadows.len(),
            at_rest.overview_subtitle(),
        ),
        (false, true, 1, "2 px · Subtle".to_owned())
    );
    assert_close(at_rest.shadows[0].opacity, 0.38);
    assert_eq!(
        (at_rest.shadows[0].blur, at_rest.shadows[0].offset_y),
        (20.0, 8.0)
    );

    let focused = resolve_window_style(WindowStyleState::Focused, tokens);
    assert_eq!(
        (
            focused.border.thickness,
            &focused.border.color_ref,
            focused.glow_enabled,
            focused.glows.len(),
        ),
        (2.0, &StyleColorRef::token("border.accent"), true, 2)
    );
    assert_close(focused.glows[0].opacity, 0.26);
    assert_eq!(
        (
            focused.glows[0].placement,
            focused.glows[0].blur,
            focused.glows[0].spread,
        ),
        (GlowPlacement::Outer, 18.0, 1.0)
    );
    assert_close(focused.glows[1].opacity, 0.14);
    assert_eq!(
        (focused.glows[1].placement, focused.glows[1].blur),
        (GlowPlacement::Inner, 4.0)
    );
}

fn verify_arctic_dusk_motion_states(tokens: &SemanticTokens) {
    let dragging = resolve_window_style(WindowStyleState::Dragging, tokens);
    assert_eq!(
        (
            dragging.border.thickness,
            &dragging.border.color_ref,
            dragging.glow_enabled,
            dragging.glows.len(),
        ),
        (3.0, &StyleColorRef::token("text.warning"), true, 1)
    );
    assert_close(dragging.glows[0].opacity, 0.32);
    assert_eq!(
        (dragging.glows[0].blur, dragging.glows[0].spread),
        (22.0, 2.0)
    );
    assert_close(dragging.shadows[0].opacity, 0.55);
    assert_eq!(
        (
            dragging.shadows[0].blur,
            dragging.shadows[0].offset_y,
            dragging.shadows[0].spread,
        ),
        (32.0, 16.0, 2.0)
    );

    let moving = resolve_window_style(WindowStyleState::Moving, tokens);
    assert_eq!(
        (
            moving.border.thickness,
            &moving.border.color_ref,
            moving.glow_enabled,
        ),
        (1.0, &StyleColorRef::token("text.muted"), false)
    );
    assert_close(moving.shadows[0].opacity, 0.24);
    assert_eq!(
        (moving.shadows[0].blur, moving.shadows[0].offset_y),
        (10.0, 4.0)
    );
}

#[test]
fn arctic_dusk_defaults_match_specification() {
    let tokens = SemanticTokens::dark_default();
    verify_arctic_dusk_base_states(&tokens);
    verify_arctic_dusk_motion_states(&tokens);
}

#[test]
fn state_priority_dragging_over_moving_over_focused_over_at_rest() {
    let cases = [
        ((true, true, true), WindowStyleState::Dragging),
        ((false, true, true), WindowStyleState::Moving),
        ((false, false, true), WindowStyleState::Focused),
        ((false, false, false), WindowStyleState::AtRest),
    ];
    for ((grabbed, moving, focused), expected) in cases {
        assert_eq!(
            WindowStyleState::from_flags(grabbed, moving, focused),
            expected
        );
    }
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
    assert_eq!(
        (
            linked.inherited_from_at_rest,
            linked.border.thickness,
            linked.glow_enabled
        ),
        (true, 4.0, false)
    );

    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Dragging)
        .use_at_rest = Some(false);
    let unlinked = resolve_window_style(WindowStyleState::Dragging, &tokens);
    assert_eq!(
        (
            unlinked.inherited_from_at_rest,
            &unlinked.border.color_ref,
            unlinked.border.thickness,
            unlinked.glow_enabled,
        ),
        (
            false,
            &StyleColorRef::Hex(Rgba::from_rgb8(0xc5, 0xa3, 0xff)),
            3.0,
            true,
        )
    );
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

fn verify_focused_border_roundtrip(
    border: BorderStyleOverride,
    field: WindowStyleField,
    expected_toml: &str,
    expected_subtitle: &str,
) -> ResolvedWindowStyle {
    let mut tokens = crate::SemanticTokens::dark_default();
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused)
        .border = Some(border);

    let resolved = resolve_window_style(WindowStyleState::Focused, &tokens);
    assert_eq!(resolved.overview_subtitle(), expected_subtitle);
    assert_eq!(
        tokens
            .window_styles
            .overridden_fields(WindowStyleState::Focused),
        vec![field]
    );

    let toml_str = toml::to_string(&tokens.window_styles.overrides).expect("serialize overrides");
    assert!(toml_str.contains(expected_toml));
    let parsed: WindowStylesOverride = toml::from_str(&toml_str).expect("deserialize overrides");
    assert_eq!(parsed, tokens.window_styles.overrides);

    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused)
        .reset_field(field);
    assert!(tokens.window_styles.overrides.is_empty());
    resolved
}

#[test]
fn border_edges_single_edge_roundtrips_resolves_and_resets() {
    let resolved = verify_focused_border_roundtrip(
        BorderStyleOverride {
            edges: Some(BorderEdges::Bottom),
            ..BorderStyleOverride::default()
        },
        WindowStyleField::BorderEdges,
        "edges = \"bottom\"",
        "2 px Bottom · Accent",
    );
    assert_eq!(resolved.border.edges, BorderEdges::Bottom);
    assert_eq!(resolved.border.edges.widths(2.0), [0.0, 0.0, 2.0, 0.0]);
}

#[test]
fn border_effects_roundtrip_resolve_and_reset() {
    let cases = [
        (
            BorderEffect::PlasmaLightning,
            "effect = \"plasma_lightning\"",
            "Plasma · Accent",
        ),
        (BorderEffect::Fire, "effect = \"fire\"", "Fire · Accent"),
        (
            BorderEffect::LiquidMetal,
            "effect = \"liquid_metal\"",
            "Metal · Accent",
        ),
        (
            BorderEffect::BrushedMetal,
            "effect = \"brushed_metal\"",
            "Brushed · Accent",
        ),
    ];
    for (effect, expected_toml, expected_subtitle) in cases {
        let resolved = verify_focused_border_roundtrip(
            BorderStyleOverride {
                effect: Some(effect),
                ..BorderStyleOverride::default()
            },
            WindowStyleField::BorderEffect,
            expected_toml,
            expected_subtitle,
        );
        assert_eq!(resolved.border.effect, effect);
        assert!(resolved.border.is_visible());
    }
}

#[test]
fn bar_background_color_resolves_roundtrips_and_survives_tone_changes() {
    let mut tokens = crate::SemanticTokens::dark_default();
    assert_eq!(resolve_bar_background_color(&tokens), None);

    let token_ref = StyleColorRef::token("surface.elevated");
    tokens.bar_background_color = Some(token_ref.clone());
    assert_eq!(
        resolve_bar_background_color(&tokens),
        Some(tokens.surface.elevated.with_alpha(1.0))
    );
    assert_eq!(token_ref.display_label(), "Surface · Elevated");
    assert_eq!(token_ref.short_label(), "Elevated");

    let toned = tokens.with_tone(crate::ThemeTone::Contrast);
    assert_eq!(toned.bar_background_color, Some(token_ref.clone()));
    assert_eq!(
        resolve_bar_background_color(&toned),
        Some(toned.surface.elevated.with_alpha(1.0))
    );

    let hex_ref = StyleColorRef::hex_rgb(0x18, 0x28, 0x38);
    tokens.bar_background_color = Some(hex_ref.clone());
    assert_eq!(
        resolve_bar_background_color(&tokens),
        Some(crate::Rgba::from_rgb8(0x18, 0x28, 0x38))
    );
    assert_eq!(
        tokens
            .with_tone(crate::ThemeTone::Lighter)
            .bar_background_color,
        Some(hex_ref.clone())
    );

    tokens.bar_background_color = Some(StyleColorRef::token("surface.nonexistent"));
    assert_eq!(
        resolve_bar_background_color(&tokens),
        Some(tokens.surface.bar.with_alpha(1.0))
    );

    let legacy = crate::ThemeOverride::from_toml_str("preset = \"everfjord\"\n")
        .expect("parse legacy theme.toml");
    assert_eq!(legacy.bar_background_color, None);

    let token_toml = crate::ThemeOverride::from_toml_str(
        "bar_background_color = { token = \"surface.raised\" }\n",
    )
    .expect("parse token bar bg");
    assert_eq!(
        token_toml.bar_background_color,
        Some(StyleColorRef::token("surface.raised"))
    );

    let hex_toml = crate::ThemeOverride::from_toml_str("bar_background_color = \"#224466\"\n")
        .expect("parse hex bar bg");
    assert_eq!(
        hex_toml.bar_background_color,
        Some(StyleColorRef::hex_rgb(0x22, 0x44, 0x66))
    );

    let full = crate::tokens_to_full_override(&tokens);
    assert_eq!(
        full.bar_background_color,
        Some(StyleColorRef::token("surface.nonexistent"))
    );
}
