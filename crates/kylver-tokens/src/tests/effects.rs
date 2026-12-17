// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn surface_effects_tokens_backwards_compat_and_explicit_toggles() {
    // Legacy [effects] table without explicit toggle/border flags deserializes cleanly.
    let legacy: SurfaceEffectsTokens = toml::from_str(
        r#"
shadow_blur = 16.0
shadow_spread = -1.0
shadow_offset_y = 5.0
glow_blur = 14.0
glow_spread = 2.0
"#,
    )
    .expect("legacy SurfaceEffectsTokens must parse");
    assert_eq!(legacy.shadow_blur, 16.0);
    assert_eq!(legacy.glow_blur, 14.0);
    assert_legacy_glow(&legacy);
    assert_legacy_shadow(&legacy);
    assert!(legacy.panel_border);
    assert!(legacy.bar_border);
    assert_legacy_decorations(&legacy);

    check_explicit_effects_round_trip();

    // Sparse ThemeOverride applies explicit toggles without erasing blur values.
    let ov = ThemeOverride::from_toml_str(
        r#"
[effects]
glow_enabled = false
bar_glow = true
shadow_enabled = false
bar_shadow = true
panel_border = false
bar_border = false
bar_decoration_effects = true
shell_inherit_decorations = true
"#,
    )
    .expect("sparse effects override must parse");
    let mut tokens = SemanticTokens::dark_default();
    ov.apply_to(&mut tokens);
    assert_override_glow(&tokens);
    assert_override_shadow(&tokens);
    assert_custom_borders(&tokens.effects);
}

fn assert_legacy_glow(legacy: &SurfaceEffectsTokens) {
    assert_eq!(legacy.glow_enabled, None);
    assert!(!legacy.bar_glow);
}

fn assert_legacy_shadow(legacy: &SurfaceEffectsTokens) {
    assert_eq!(legacy.shadow_enabled, None);
    assert!(!legacy.bar_shadow);
}

fn assert_legacy_decorations(legacy: &SurfaceEffectsTokens) {
    assert!(!legacy.bar_decoration_effects);
    assert!(!legacy.shell_inherit_decorations);
}

fn check_explicit_effects_round_trip() {
    // Explicit flags deserialize and round-trip cleanly.
    let explicit: SurfaceEffectsTokens = toml::from_str(
        r#"
shadow_blur = 20.0
shadow_spread = 0.0
shadow_offset_y = 6.0
glow_blur = 18.0
glow_spread = 0.0
glow_enabled = false
bar_glow = true
shadow_enabled = true
bar_shadow = true
panel_border = false
bar_border = false
bar_decoration_effects = true
shell_inherit_decorations = true
"#,
    )
    .expect("explicit SurfaceEffectsTokens must parse");
    assert_eq!(explicit.glow_enabled, Some(false));
    assert!(explicit.bar_glow);
    assert_enabled_shadow(&explicit);
    assert_custom_borders(&explicit);

    let serialized = toml::to_string_pretty(&explicit).expect("serialize explicit effects");
    let reparsed: SurfaceEffectsTokens =
        toml::from_str(&serialized).expect("reparse explicit effects");
    assert_eq!(reparsed, explicit);
}

fn assert_override_glow(tokens: &SemanticTokens) {
    assert_eq!(tokens.effects.glow_enabled, Some(false));
    assert_eq!(tokens.effects.glow_blur, 18.0);
    assert!(tokens.effects.bar_glow);
}

fn assert_override_shadow(tokens: &SemanticTokens) {
    assert_eq!(tokens.effects.shadow_enabled, Some(false));
    assert_eq!(tokens.effects.shadow_blur, 20.0);
    assert!(tokens.effects.bar_shadow);
}
