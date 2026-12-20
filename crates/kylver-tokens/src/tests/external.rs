// SPDX-License-Identifier: MIT

use crate::*;
use std::fs;
use tempfile::TempDir;

#[test]
fn sparse_toml_round_trip_with_and_without_ansi_and_external() {
    check_minimal_theme();

    // 2. Sparse ThemeOverride with partial [ansi] and [external] merges cleanly over preset.
    let ov = ThemeOverride::from_toml_str(
        r##"
preset = "tokyo-night"

[ansi]
red = "#ff3355"
bright_green = "#aaff77"

[external.neovim]
colorscheme = "tokyonight-moon"

[external.helix]
theme = "tokyonight"
"##,
    )
    .expect("sparse override with partial ansi and external");

    let mut tokens = SemanticTokens::default();
    let resolved_slug = ov.apply_to(&mut tokens);
    assert_eq!(resolved_slug.as_deref(), Some("tokyo-night"));

    let base_tokyo = tokyo_night();
    let expected_ansi = base_tokyo.resolved_ansi();
    let actual_ansi = tokens.resolved_ansi();
    assert_eq!(
        actual_ansi.red,
        Rgba::from_hex("#ff3355").expect("valid red hex")
    );
    assert_eq!(
        actual_ansi.bright_green,
        Rgba::from_hex("#aaff77").expect("valid bright_green hex")
    );
    assert_inherited_colors(&actual_ansi, &expected_ansi);

    assert_neovim_hints(&tokens);
    assert_editor_themes(&tokens);

    // Full SemanticTokens with explicit [ansi] and [external] round-trips identically.
    let serialized_full =
        toml::to_string_pretty(&tokens).expect("serialize full tokens with ansi/external");
    assert!(serialized_full.contains("[ansi]"));
    assert!(serialized_full.contains("[external.neovim]"));
    let reparsed_full: SemanticTokens =
        toml::from_str(&serialized_full).expect("reparse full tokens");
    assert_eq!(reparsed_full, tokens);

    // 3. Clearing an external key via empty string removes only that key.
    let clear_ov = ThemeOverride::from_toml_str(
        r#"
[external.helix]
theme = ""
"#,
    )
    .expect("clear override");
    clear_ov.apply_to(&mut tokens);
    assert!(!tokens.external.contains_key("helix"));
    assert!(tokens.external.contains_key("zed"));

    check_persisted_ansi_and_external();
}

#[test]
fn all_bundled_presets_include_curated_ansi_and_external_hints() {
    for preset in bundled_presets() {
        assert!(
            preset.ansi.is_some(),
            "preset `{}` must ship a curated [ansi] palette",
            preset.name
        );
        for target in ["neovim", "zed", "vscode"] {
            let hints = preset
                .external
                .get(target)
                .unwrap_or_else(|| panic!("preset `{}` missing [external.{target}]", preset.name));
            assert!(
                !hints.is_empty(),
                "preset `{}` [external.{target}] must not be empty",
                preset.name
            );
        }
    }
}

#[test]
fn standalone_custom_theme_does_not_inherit_arctic_dusk_ansi_or_external() {
    let dir = TempDir::new().expect("tempdir");
    let themes_dir = dir.path().join("themes");
    fs::create_dir_all(&themes_dir).expect("mkdir themes");

    fs::write(
        themes_dir.join("obsidian-rose.toml"),
        r##"
name = "obsidian-rose"
is_light = false

[surface]
base = "#18141c"
accent = "#e0569c"

[text]
strong = "#f5edf8"
base = "#dccfe3"
muted = "#9e8ea8"
accent = "#f072b4"
danger = "#ff5c7c"
warning = "#f4b961"
success = "#6bd490"
"##,
    )
    .expect("write standalone custom theme");

    let (slug, tokens) = resolve_theme_in_dirs("obsidian-rose", std::slice::from_ref(&themes_dir))
        .expect("custom theme must resolve");
    assert_eq!(slug, "obsidian-rose");
    assert!(
        tokens.ansi.is_none(),
        "standalone custom theme without [ansi] must not inherit Arctic Dusk's explicit ANSI palette"
    );
    assert!(
        tokens.external.is_empty(),
        "standalone custom theme without [external] must not inherit Everforest Dark hints"
    );

    // Derived ANSI must reflect the custom theme's own palette rather than Arctic Dusk.
    let derived = tokens.resolved_ansi();
    assert_ne!(derived, AnsiPalette::kylver_default());
    assert_eq!(
        derived.red,
        Rgba::from_hex("#ff5c7c").expect("valid custom danger hex")
    );
}

#[test]
fn persist_user_override_external_suppression_survives_reload_and_normalized_merges_trimmed_targets()
 {
    let dir = TempDir::new().expect("tempdir");
    let user_path = dir.path().join("theme.toml");
    fs::write(&user_path, "preset = \"tokyo-night\"\n").expect("seed tokyo-night theme.toml");

    let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));
    assert_eq!(
        store
            .snapshot()
            .tokens
            .external
            .get("neovim")
            .and_then(|m| m.get("colorscheme"))
            .map(String::as_str),
        Some("tokyonight-night")
    );

    // Explicitly suppress inherited `neovim.colorscheme` with `""`.
    let mut suppress = std::collections::BTreeMap::new();
    suppress.insert(
        "neovim".to_owned(),
        std::collections::BTreeMap::from([("colorscheme".to_owned(), String::new())]),
    );
    store
        .persist_user_override(&ThemeOverride {
            external: suppress,
            ..ThemeOverride::default()
        })
        .expect("persist external suppression");

    // The empty string suppression must remain persisted in theme.toml so reload does not
    // resurrect Tokyo Night's `colorscheme`.
    let raw = fs::read_to_string(&user_path).expect("read theme.toml");
    assert!(
        raw.contains("colorscheme = \"\""),
        "expected explicit empty suppression in theme.toml, got:\n{raw}"
    );

    let reloaded = store.reload();
    assert_suppression(&reloaded);

    check_trimmed_target_collision();
}

fn check_minimal_theme() {
    // 1. Minimal TOML without [ansi] or [external] deserializes cleanly and derives valid ANSI.
    let minimal_toml = r##"
name = "minimal-slate"
is_light = false

[surface]
base = "#1e222a"
accent = "#61afef"

[text]
strong = "#e5e9f0"
base = "#cbd5e1"
muted = "#94a3b8"
"##;
    let minimal: SemanticTokens =
        toml::from_str(minimal_toml).expect("minimal SemanticTokens without [ansi]/[external]");
    assert!(
        minimal.ansi.is_none(),
        "omitted [ansi] must deserialize as None"
    );
    assert!(
        minimal.external.is_empty(),
        "omitted [external] must deserialize as empty"
    );

    let serialized_minimal =
        toml::to_string_pretty(&minimal).expect("serialize minimal without ansi/external");
    assert!(
        !serialized_minimal.contains("[ansi]"),
        "None ansi should be skipped on serialize"
    );
    assert!(
        !serialized_minimal.contains("[external"),
        "empty external map should be skipped on serialize"
    );
    let derived = minimal.resolved_ansi();
    for idx in [1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
        assert!(
            minimal.surface.base.contrast_ratio(derived.as_array()[idx]) >= 3.0,
            "derived ANSI {idx} must meet >= 3.0:1"
        );
    }
}

fn assert_inherited_colors(actual_ansi: &AnsiPalette, expected_ansi: &AnsiPalette) {
    // Untouched ANSI slots remain from tokyo-night.
    assert_eq!(actual_ansi.blue, expected_ansi.blue);
    assert_eq!(actual_ansi.cyan, expected_ansi.cyan);
    assert_eq!(actual_ansi.bright_white, expected_ansi.bright_white);
}

fn assert_neovim_hints(tokens: &SemanticTokens) {
    // External hints merged sparsely per target: neovim colorscheme updated while background
    // and zed/vscode hints survive, plus new helix target added.
    assert_eq!(
        tokens
            .external
            .get("neovim")
            .and_then(|m| m.get("colorscheme"))
            .map(String::as_str),
        Some("tokyonight-moon")
    );
    assert_eq!(
        tokens
            .external
            .get("neovim")
            .and_then(|m| m.get("background"))
            .map(String::as_str),
        Some("dark")
    );
}

fn assert_editor_themes(tokens: &SemanticTokens) {
    assert_eq!(
        tokens
            .external
            .get("zed")
            .and_then(|m| m.get("theme"))
            .map(String::as_str),
        Some("Tokyo Night")
    );
    assert_eq!(
        tokens
            .external
            .get("helix")
            .and_then(|m| m.get("theme"))
            .map(String::as_str),
        Some("tokyonight")
    );
}

fn check_persisted_ansi_and_external() {
    // 4. persist_user_override writes [ansi] and [external] cleanly and reloads identically.
    let dir = TempDir::new().expect("tempdir");
    let user_path = dir.path().join("theme.toml");
    fs::write(&user_path, "preset = \"nord\"\n").expect("seed nord theme.toml");
    let store = ThemeStore::load_from_paths(None, Some(user_path));
    let mut ext_patch = std::collections::BTreeMap::new();
    ext_patch.insert(
        "neovim".to_owned(),
        std::collections::BTreeMap::from([("colorscheme".to_owned(), "nordic".to_owned())]),
    );
    store
        .persist_user_override(&ThemeOverride {
            ansi: Some(AnsiOverride {
                magenta: Some(Rgba::from_rgb8(0xd0, 0x70, 0xc0)),
                ..AnsiOverride::default()
            }),
            external: ext_patch,
            ..ThemeOverride::default()
        })
        .expect("persist ansi and external override");
    let reloaded = store.reload();
    assert_eq!(
        reloaded.tokens.resolved_ansi().magenta,
        Rgba::from_rgb8(0xd0, 0x70, 0xc0)
    );
    assert_eq!(
        reloaded
            .tokens
            .external
            .get("neovim")
            .and_then(|m| m.get("colorscheme"))
            .map(String::as_str),
        Some("nordic")
    );
    assert_eq!(
        reloaded
            .tokens
            .external
            .get("zed")
            .and_then(|m| m.get("theme"))
            .map(String::as_str),
        Some("Nord")
    );
}

fn assert_suppression(reloaded: &ThemeSnapshot) {
    assert_eq!(
        reloaded
            .tokens
            .external
            .get("neovim")
            .and_then(|m| m.get("colorscheme")),
        None,
        "suppressed inherited external hint must not resurrect on reload"
    );
    assert_eq!(
        reloaded
            .tokens
            .external
            .get("neovim")
            .and_then(|m| m.get("background"))
            .map(String::as_str),
        Some("dark"),
        "sibling external hints must survive"
    );
    assert_eq!(
        reloaded
            .tokens
            .external
            .get("zed")
            .and_then(|m| m.get("theme"))
            .map(String::as_str),
        Some("Tokyo Night")
    );
}

fn check_trimmed_target_collision() {
    // SemanticTokens::normalized() must merge colliding trimmed target keys instead of
    // overwriting one target sub-map with the other.
    let mut tokens = SemanticTokens::dark_default();
    tokens.external.clear();
    tokens.external.insert(
        " neovim ".to_owned(),
        std::collections::BTreeMap::from([("colorscheme".to_owned(), "kanagawa".to_owned())]),
    );
    tokens.external.insert(
        "neovim".to_owned(),
        std::collections::BTreeMap::from([("background".to_owned(), "dark".to_owned())]),
    );
    let normalized = tokens.normalized();
    let nvim = normalized
        .external
        .get("neovim")
        .expect("merged neovim hints present");
    assert_eq!(
        nvim.get("colorscheme").map(String::as_str),
        Some("kanagawa")
    );
    assert_eq!(nvim.get("background").map(String::as_str), Some("dark"));
}
