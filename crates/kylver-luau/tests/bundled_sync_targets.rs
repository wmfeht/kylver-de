// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use kylver_luau::{
    ManagedBlockPlacement, ManifestSource, ReloadAction, SyncContextInput, SyncDefaultMode, SyncOp,
    SyncPathsInput, SyncPlan, SyncPlugin, discover_sync_plugins_with_sources,
};
use kylver_tokens::{InputConfig, SemanticTokens, ThemeTone, preset_by_name};

const EXPECTED_BUNDLED_TARGETS: &[&str] = &[
    "kylver.alacritty",
    "kylver.btop",
    "kylver.fastfetch",
    "kylver.foot",
    "kylver.ghostty",
    "kylver.gtk",
    "kylver.kitty",
    "kylver.neovim",
    "kylver.obsidian",
    "kylver.opencode-cli",
    "kylver.opencode-desktop",
    "kylver.qt",
    "kylver.strata",
    "kylver.tmux",
    "kylver.vscode",
    "kylver.xresources",
    "kylver.zed",
];

const TEST_THEMES: &[&str] = &["kylver", "tokyo-night", "kylver-light"];

const TEST_TONES: &[ThemeTone] = &[
    ThemeTone::Default,
    ThemeTone::Darker,
    ThemeTone::Lighter,
    ThemeTone::Contrast,
];

fn repo_sync_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../sync")
        .canonicalize()
        .expect("resolve repository sync/ directory")
}

fn sample_paths() -> SyncPathsInput {
    SyncPathsInput {
        home: "/home/tester".to_owned(),
        config_home: "/home/tester/.config".to_owned(),
        data_home: "/home/tester/.local/share".to_owned(),
        cache_home: "/home/tester/.cache".to_owned(),
        state_home: "/home/tester/.local/state".to_owned(),
    }
}

fn sample_input_config() -> InputConfig {
    let mut cfg = InputConfig::default();
    cfg.cursor.theme = Some("Bibata-Modern-Classic".to_owned());
    cfg.cursor.size = Some(24);
    cfg
}

fn load_all_bundled_sync_plugins() -> BTreeMap<String, SyncPlugin> {
    let sync_dir = repo_sync_dir();
    let discovered = discover_sync_plugins_with_sources(&[(sync_dir, ManifestSource::Bundled)]);
    let mut plugins = BTreeMap::new();
    for item in discovered {
        let plugin = item.unwrap_or_else(|(path, err)| {
            panic!(
                "failed to load bundled sync plugin {}: {err}",
                path.display()
            )
        });
        plugin.manifest().validate().unwrap_or_else(|err| {
            panic!(
                "manifest validation failed for {}: {err}",
                plugin.manifest().id
            )
        });
        let id = plugin.manifest().id.clone();
        assert!(
            plugins.insert(id.clone(), plugin).is_none(),
            "duplicate bundled sync target id `{id}`"
        );
    }
    plugins
}

fn build_context(theme_slug: &str, tone: ThemeTone) -> SyncContextInput {
    let raw_tokens: SemanticTokens = preset_by_name(theme_slug)
        .unwrap_or_else(|| panic!("missing bundled preset `{theme_slug}`"));
    let input = sample_input_config();
    let mut ctx = SyncContextInput::from_tokens(raw_tokens, tone, &input, sample_paths());
    ctx.appearance.icon_theme = Some("Papirus-Dark".to_owned());
    ctx
}

fn collect_serialized_payloads(plan: &SyncPlan) -> String {
    let mut out = String::new();
    for op in &plan.ops {
        match op {
            SyncOp::Write { content, .. } | SyncOp::ManagedBlock { content, .. } => {
                out.push_str(content);
                out.push('\n');
            }
            SyncOp::MergeJson { patch, .. } | SyncOp::MergeToml { patch, .. } => {
                out.push_str(&serde_json::to_string(patch).expect("serialize patch"));
                out.push('\n');
            }
            SyncOp::MergeIni { sections, .. } => {
                out.push_str(&serde_json::to_string(sections).expect("serialize ini sections"));
                out.push('\n');
            }
            SyncOp::Symlink { target, .. } => {
                out.push_str(target);
                out.push('\n');
            }
            SyncOp::Remove { path } => {
                out.push_str(path);
                out.push('\n');
            }
            SyncOp::GSettings { schema, key, value } => {
                out.push_str(schema);
                out.push('.');
                out.push_str(key);
                out.push('=');
                out.push_str(&value.to_plain_string());
                out.push('\n');
            }
        }
    }
    out
}

fn assert_no_unexpanded_placeholders(
    target_id: &str,
    theme: &str,
    tone: ThemeTone,
    plan: &SyncPlan,
) {
    for (idx, op) in plan.ops.iter().enumerate() {
        match op {
            SyncOp::Write { path, content, .. } | SyncOp::ManagedBlock { path, content, .. } => {
                assert!(
                    !content.contains("{{"),
                    "{target_id} ({theme}/{tone:?}) ops[{idx}] ({path}) contains unexpanded `{{{{` placeholder:\n{content}"
                );
                assert!(
                    !content.contains("}}"),
                    "{target_id} ({theme}/{tone:?}) ops[{idx}] ({path}) contains unexpanded `}}}}` placeholder:\n{content}"
                );
            }
            _ => {}
        }
    }
}

#[test]
fn all_bundled_sync_targets_exist_and_validate() {
    let plugins = load_all_bundled_sync_plugins();
    let actual: BTreeSet<&str> = plugins.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = EXPECTED_BUNDLED_TARGETS.iter().copied().collect();

    assert_eq!(
        actual, expected,
        "bundled sync targets in sync/ must match the expected targets"
    );

    for (id, plugin) in &plugins {
        let manifest = plugin.manifest();
        assert_manifest_metadata(id, manifest);
        assert!(
            !manifest.settings_schema.is_empty(),
            "{id}: expected RuneShell settings_schema entries"
        );
        for field in &manifest.settings_schema {
            assert!(
                manifest.defaults.contains_key(&field.key),
                "{id}: settings_schema key `{}` missing from [defaults]",
                field.key
            );
        }
        assert!(
            !manifest.permissions.writes.is_empty(),
            "{id}: expected non-empty permissions.writes"
        );
    }
}

fn assert_manifest_metadata(id: &str, manifest: &kylver_luau::SyncManifest) {
    assert_eq!(manifest.id, id);
    assert!(!manifest.name.trim().is_empty(), "{id}: empty name");
    assert!(
        !manifest.description.trim().is_empty(),
        "{id}: empty description"
    );
    assert_eq!(
        manifest.default_mode,
        SyncDefaultMode::OptIn,
        "{id}: bundled sync plugins must declare default_mode = \"opt-in\""
    );
}

#[test]
fn all_bundled_sync_targets_evaluate_cleanly_across_themes_and_tones() {
    let plugins = load_all_bundled_sync_plugins();
    let mut evaluation_count = 0usize;

    for (id, plugin) in &plugins {
        for &theme_slug in TEST_THEMES {
            let mut tone_payloads: HashMap<ThemeTone, String> = HashMap::new();

            for &tone in TEST_TONES {
                let ctx = build_context(theme_slug, tone);
                let plan = plugin.reduce(&ctx).unwrap_or_else(|err| {
                    panic!("{id} failed reduce for {theme_slug}/{tone:?}: {err}")
                });

                assert!(
                    !plan.ops.is_empty(),
                    "{id} emitted empty ops for {theme_slug}/{tone:?}"
                );
                plan.validate_against(plugin.manifest())
                    .unwrap_or_else(|err| {
                        panic!("{id} plan failed validate_against for {theme_slug}/{tone:?}: {err}")
                    });
                assert_no_unexpanded_placeholders(id, theme_slug, tone, &plan);

                tone_payloads.insert(tone, collect_serialized_payloads(&plan));
                evaluation_count += 1;
            }

            assert_tone_shifts(plugin, theme_slug, &tone_payloads);
        }
    }

    assert_eq!(
        evaluation_count,
        EXPECTED_BUNDLED_TARGETS.len() * TEST_THEMES.len() * TEST_TONES.len(),
        "expected one evaluation per target, theme and tone"
    );
}

fn assert_tone_shifts(
    plugin: &SyncPlugin,
    theme_slug: &str,
    tone_payloads: &HashMap<ThemeTone, String>,
) {
    let id = plugin.manifest().id.as_str();
    // Every bundled target must reflect tone shifts; fastfetch uses only
    // text.strong/text.accent, which shift on Contrast and stay fixed on Darker/Lighter
    // whenever they already satisfy contrast floors.
    let default_out = &tone_payloads[&ThemeTone::Default];
    let darker_out = &tone_payloads[&ThemeTone::Darker];
    let lighter_out = &tone_payloads[&ThemeTone::Lighter];
    let contrast_out = &tone_payloads[&ThemeTone::Contrast];

    if id != "kylver.fastfetch" {
        for (tone, output) in [("Darker", darker_out), ("Lighter", lighter_out)] {
            assert_ne!(
                default_out, output,
                "{id} ({theme_slug}): {tone} tone did not change rendered output vs Default"
            );
        }
    }
    assert_ne!(
        default_out, contrast_out,
        "{id} ({theme_slug}): Contrast tone did not change rendered output vs Default"
    );
    assert_ne!(
        darker_out, contrast_out,
        "{id} ({theme_slug}): Contrast tone produced identical output to Darker"
    );
}

#[test]
fn gtk_uses_top_css_managed_block_and_emits_file_ops_before_gsettings() {
    let plugins = load_all_bundled_sync_plugins();
    let gtk = &plugins["kylver.gtk"];

    assert!(
        gtk.manifest().permissions.reads.is_empty(),
        "kylver.gtk should not declare unused permissions.reads"
    );

    let ctx = build_context("kylver", ThemeTone::Default);
    let plan = gtk.reduce(&ctx).expect("gtk reduce");

    let mut seen_gsettings = false;
    let mut found_gtk3_block = false;
    let mut found_gtk4_block = false;
    for op in &plan.ops {
        match op {
            SyncOp::GSettings { .. } => {
                seen_gsettings = true;
            }
            SyncOp::ManagedBlock {
                path,
                marker,
                comment,
                content,
                create_if_missing,
                placement,
            } => {
                assert!(
                    !seen_gsettings,
                    "file op `{path}` must be emitted before gsettings ops"
                );
                assert_css_marker(marker, comment);
                assert_eq!(*placement, ManagedBlockPlacement::Top);
                assert!(!*create_if_missing);
                assert_eq!(content, "@import url(\"kylver-colors.css\");");
                if path == "$XDG_CONFIG_HOME/gtk-3.0/gtk.css" {
                    found_gtk3_block = true;
                } else if path == "$XDG_CONFIG_HOME/gtk-4.0/gtk.css" {
                    found_gtk4_block = true;
                }
            }
            other => {
                assert!(
                    !seen_gsettings,
                    "file op `{other:?}` must be emitted before gsettings ops"
                );
            }
        }
    }

    assert!(seen_gsettings, "expected gsettings ops after file ops");
    assert!(
        found_gtk3_block,
        "expected managed_block for gtk-3.0/gtk.css"
    );
    assert!(
        found_gtk4_block,
        "expected managed_block for gtk-4.0/gtk.css"
    );
}

fn assert_css_marker(marker: &str, comment: &str) {
    assert_eq!(marker, "kylver.gtk");
    assert_eq!(comment, "/*");
}

#[test]
fn alacritty_foot_zed_tmux_and_vscode_preserve_user_configs_and_cover_variants() {
    let plugins = load_all_bundled_sync_plugins();

    assert_alacritty_import(&plugins["kylver.alacritty"]);
    assert_foot_include(&plugins["kylver.foot"]);
    assert_zed_color_only(&plugins["kylver.zed"]);
    assert_tmux_variants(&plugins["kylver.tmux"]);
    assert_vscode_variants(&plugins["kylver.vscode"]);
}

fn assert_alacritty_import(alacritty: &SyncPlugin) {
    let alacritty_plan = alacritty
        .reduce(&build_context("kylver", ThemeTone::Default))
        .expect("alacritty reduce");
    let has_append_import = alacritty_plan.ops.iter().any(|op| {
        matches!(
            op,
            SyncOp::MergeToml {
                path,
                create_if_missing: false,
                append_arrays,
                ..
            } if path == "$XDG_CONFIG_HOME/alacritty/alacritty.toml"
                && append_arrays == &vec!["general.import".to_owned()]
        )
    });
    assert!(
        has_append_import,
        "kylver.alacritty must set append_arrays = [\"general.import\"] on alacritty.toml"
    );
}

fn assert_foot_include(foot: &SyncPlugin) {
    let foot_plan = foot
        .reduce(&build_context("kylver", ThemeTone::Default))
        .expect("foot reduce");
    let has_top_foot_block = foot_plan.ops.iter().any(|op| {
        matches!(
            op,
            SyncOp::ManagedBlock {
                path,
                placement: ManagedBlockPlacement::Top,
                create_if_missing: false,
                content,
                ..
            } if path == "$XDG_CONFIG_HOME/foot/foot.ini"
                && content.starts_with("[main]\ninclude=")
        )
    });
    assert!(
        has_top_foot_block,
        "kylver.foot must place [main]\\ninclude=... at placement = Top in foot.ini"
    );
}

fn assert_zed_color_only(zed: &SyncPlugin) {
    // Zed writes a complete native color theme file (`themes/kylver.json`) and keeps
    // `settings.json` strictly color-only: only `theme` (light + dark = "Kylver"), with no
    // `experimental.theme_overrides`, font, or other editor settings.
    assert!(
        !zed.manifest().defaults.contains_key("sync_fonts"),
        "kylver.zed must not expose font sync defaults"
    );
    assert!(
        zed.manifest()
            .settings_schema
            .iter()
            .all(|field| field.key != "sync_fonts"),
        "kylver.zed must not expose font sync settings"
    );
    for (theme_slug, expected_appearance) in [("tokyo-night", "dark"), ("kylver-light", "light")] {
        let zed_plan = zed
            .reduce(&build_context(theme_slug, ThemeTone::Default))
            .expect("zed reduce");
        assert_eq!(
            zed_plan.ops.len(),
            2,
            "zed ({theme_slug}) must emit write + merge_json"
        );

        assert_zed_theme(&zed_plan.ops[0], expected_appearance);
        assert_zed_settings(&zed_plan.ops[1], expected_appearance);
    }
}

fn assert_zed_theme(op: &SyncOp, expected_appearance: &str) {
    let theme_json_str = match op {
        SyncOp::Write { path, content, .. } => {
            assert_eq!(path, "$XDG_CONFIG_HOME/zed/themes/kylver.json");
            content
        }
        other => panic!("expected Write op for zed theme file, got {other:?}"),
    };
    let theme_doc: serde_json::Value =
        serde_json::from_str(theme_json_str).expect("zed themes/kylver.json must be valid JSON");
    assert_eq!(
        theme_doc.get("name").and_then(|v| v.as_str()),
        Some("Kylver")
    );
    let theme_entry = theme_doc
        .get("themes")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .expect("zed themes[0]");
    assert_eq!(
        theme_entry.get("name").and_then(|v| v.as_str()),
        Some("Kylver")
    );
    assert_eq!(
        theme_entry.get("appearance").and_then(|v| v.as_str()),
        Some(expected_appearance)
    );
    let style = theme_entry
        .get("style")
        .and_then(|v| v.as_object())
        .expect("zed style object");
    for key in [
        "editor.background",
        "tab_bar.background",
        "terminal.ansi.blue",
    ] {
        assert!(style.contains_key(key), "missing {key}");
    }
    assert!(
        style
            .get("syntax")
            .and_then(|v| v.as_object())
            .is_some_and(|syn| syn.contains_key("keyword") && syn.contains_key("function")),
        "zed theme must map syntax highlight colors"
    );
    assert!(
        style
            .get("players")
            .and_then(|v| v.as_array())
            .is_some_and(|p| p.len() >= 4),
        "zed theme must map player cursor/selection colors"
    );
}

fn assert_zed_settings(op: &SyncOp, expected_appearance: &str) {
    let patch = match op {
        SyncOp::MergeJson {
            path,
            patch,
            create_if_missing: false,
        } => {
            assert_eq!(path, "$XDG_CONFIG_HOME/zed/settings.json");
            patch
        }
        other => panic!("expected MergeJson op for zed settings.json, got {other:?}"),
    };
    assert_eq!(
        patch.len(),
        1,
        "zed settings.json patch must only touch `theme`, got: {patch:?}"
    );
    let theme_obj = patch
        .get("theme")
        .and_then(|v| v.as_object())
        .expect("zed theme object");
    assert_eq!(
        theme_obj.get("mode").and_then(|v| v.as_str()),
        Some(expected_appearance)
    );
    assert_eq!(
        theme_obj.get("light").and_then(|v| v.as_str()),
        Some("Kylver")
    );
    assert_eq!(
        theme_obj.get("dark").and_then(|v| v.as_str()),
        Some("Kylver")
    );
}

fn assert_tmux_variants(tmux: &SyncPlugin) {
    let mut tmux_ctx = build_context("kylver", ThemeTone::Default);
    tmux_ctx.paths.config_home = "/home/user/$dir\"with\\slash".to_owned();
    let tmux_plan = tmux.reduce(&tmux_ctx).expect("tmux reduce");
    let expected_escaped =
        r#"source-file -q "/home/user/\$dir\"with\\slash/tmux/kylver-theme.conf""#;
    let tmux_blocks: Vec<&str> = tmux_plan
        .ops
        .iter()
        .filter_map(|op| match op {
            SyncOp::ManagedBlock {
                path,
                content,
                create_if_missing: false,
                ..
            } => {
                assert_eq!(content, expected_escaped);
                Some(path.as_str())
            }
            _ => None,
        })
        .collect();
    assert!(tmux_blocks.contains(&"$XDG_CONFIG_HOME/tmux/tmux.conf"));
    assert!(tmux_blocks.contains(&"$HOME/.tmux.conf"));
}

fn assert_vscode_variants(vscode: &SyncPlugin) {
    let vscode_plan = vscode
        .reduce(&build_context("tokyo-night", ThemeTone::Default))
        .expect("vscode reduce");
    let vscode_paths: Vec<&str> = vscode_plan
        .ops
        .iter()
        .filter_map(|op| match op {
            SyncOp::MergeJson {
                path,
                create_if_missing: false,
                ..
            } => Some(path.as_str()),
            _ => None,
        })
        .collect();
    assert!(vscode_paths.contains(&"$XDG_CONFIG_HOME/Code/User/settings.json"));
    assert!(vscode_paths.contains(&"$XDG_CONFIG_HOME/Code - OSS/User/settings.json"));
}

fn first_write(plan: &SyncPlan) -> &str {
    match &plan.ops[0] {
        SyncOp::Write { content, .. } => content,
        other => panic!("expected write op, got {other:?}"),
    }
}

#[test]
fn obsidian_and_opencode_desktop_generate_theme_files() {
    let plugins = load_all_bundled_sync_plugins();
    let ctx = build_context("kylver-light", ThemeTone::Contrast);

    let obsidian = plugins["kylver.obsidian"].reduce(&ctx).expect("Obsidian");
    let manifest: serde_json::Value =
        serde_json::from_str(first_write(&obsidian)).expect("Obsidian manifest");
    assert_eq!(manifest["name"], "Kylver");
    assert!(
        matches!(&obsidian.ops[1], SyncOp::Write { path, content, .. }
        if path.ends_with("/theme.css") && content.contains(".theme-light"))
    );

    let desktop = plugins["kylver.opencode-desktop"]
        .reduce(&ctx)
        .expect("OpenCode Desktop");
    let payload: serde_json::Value =
        serde_json::from_str(first_write(&desktop)).expect("OpenCode Desktop theme");
    assert_eq!(payload["id"], "kylver");
    assert_eq!(payload["meta"]["mode"], "light");
}

#[test]
fn strata_can_generate_a_theme_without_changing_settings() {
    let plugins = load_all_bundled_sync_plugins();
    let mut ctx = build_context("kylver", ThemeTone::Default);
    let default = plugins["kylver.strata"].reduce(&ctx).expect("Strata");
    let SyncOp::MergeToml {
        path,
        patch,
        create_if_missing,
        ..
    } = &default.ops[1]
    else {
        panic!("expected a Strata settings merge");
    };
    assert_eq!(path, "$XDG_CONFIG_HOME/strata/settings.toml");
    assert!(!create_if_missing);
    assert_eq!(patch["theme"], "kylver");
    assert!(!patch.contains_key("transparency_enabled"));

    for key in ["select_theme", "sync_font", "sync_roundness", "sync_motion"] {
        ctx.settings
            .insert(key.to_owned(), serde_json::json!(false));
    }
    let strata = plugins["kylver.strata"].reduce(&ctx).expect("Strata");
    assert_eq!(strata.ops.len(), 1);
    let theme: toml::Table = toml::from_str(first_write(&strata)).expect("Strata theme");
    assert_eq!(theme["name"].as_str(), Some("Kylver"));
}

#[test]
fn opencode_cli_can_generate_a_theme_without_selecting_it() {
    let plugins = load_all_bundled_sync_plugins();
    let mut ctx = build_context("kylver-light", ThemeTone::Default);
    let default = plugins["kylver.opencode-cli"]
        .reduce(&ctx)
        .expect("OpenCode CLI");
    let SyncOp::MergeJson { path, patch, .. } = &default.ops[1] else {
        panic!("expected an OpenCode CLI theme selection");
    };
    assert_eq!(path, "$XDG_CONFIG_HOME/opencode/cli.json");
    assert_eq!(patch.len(), 1);
    assert_eq!(
        patch["theme"],
        serde_json::json!({"name": "kylver", "mode": "light"})
    );

    ctx.settings
        .insert("select_theme".to_owned(), serde_json::json!(false));
    let cli = plugins["kylver.opencode-cli"]
        .reduce(&ctx)
        .expect("OpenCode CLI");
    assert_eq!(cli.ops.len(), 1);
    let theme: serde_json::Value =
        serde_json::from_str(first_write(&cli)).expect("OpenCode CLI theme");
    assert!(theme["base"]["text"].is_object());
}

#[test]
fn neovim_prefers_native_colorscheme_on_default_tone_and_sanitizes_comments() {
    let plugins = load_all_bundled_sync_plugins();
    let nvim = &plugins["kylver.neovim"];

    let default_plan = nvim
        .reduce(&build_context("tokyo-night", ThemeTone::Default))
        .expect("neovim default reduce");
    let default_lua = first_write(&default_plan);
    assert!(
        default_lua.contains("colorscheme = \"tokyonight-night\""),
        "expected native colorscheme hint on default tone:\n{default_lua}"
    );

    let darker_plan = nvim
        .reduce(&build_context("tokyo-night", ThemeTone::Darker))
        .expect("neovim darker reduce");
    let darker_lua = first_write(&darker_plan);
    assert!(
        darker_lua.contains("colorscheme = nil"),
        "expected generated palette fallback (colorscheme = nil) on Darker tone:\n{darker_lua}"
    );

    // Theme names with newlines must never inject executable lines out of the Lua header comment.
    let mut newline_ctx = build_context("tokyo-night", ThemeTone::Default);
    newline_ctx.theme.name = "Evil\nprint('pwned')\r\nTheme".to_owned();
    let newline_plan = nvim.reduce(&newline_ctx).expect("neovim newline reduce");
    let newline_lua = first_write(&newline_plan);
    let header_line = newline_lua
        .lines()
        .nth(1)
        .expect("second header comment line");
    assert!(
        header_line.starts_with("-- Theme: Evil print('pwned') Theme"),
        "expected sanitized single-line comment header, got: {header_line}"
    );
    assert!(
        newline_lua.contains("name = \"Evil\\nprint('pwned')\\r\\nTheme\""),
        "expected escaped Lua string literal:\n{newline_lua}"
    );
}

#[test]
fn kitty_settings_overrides_and_opt_in_reload_commands_validate() {
    let plugins = load_all_bundled_sync_plugins();

    // Kitty muted palette + opacity override + no unused reads
    let kitty = &plugins["kylver.kitty"];
    assert!(
        kitty.manifest().permissions.reads.is_empty(),
        "kylver.kitty should not declare unused permissions.reads"
    );
    let base_ctx = build_context("tokyo-night", ThemeTone::Default);
    let base_plan = kitty.reduce(&base_ctx).expect("kitty default reduce");

    let mut muted_ctx = base_ctx.clone();
    muted_ctx
        .settings
        .insert("palette_style".to_owned(), serde_json::json!("muted"));
    muted_ctx
        .settings
        .insert("opacity_override".to_owned(), serde_json::json!(0.85));
    let muted_plan = kitty.reduce(&muted_ctx).expect("kitty muted reduce");

    let base_conf = first_write(&base_plan);
    let muted_conf = first_write(&muted_plan);
    assert_ne!(base_conf, muted_conf);
    assert!(muted_conf.contains("background_opacity 0.85"));

    // tmux live_reload command allowlist validation
    let tmux = &plugins["kylver.tmux"];
    let mut tmux_ctx = build_context("kylver", ThemeTone::Default);
    tmux_ctx
        .settings
        .insert("live_reload".to_owned(), serde_json::json!(true));
    tmux_ctx
        .settings
        .insert("status_position".to_owned(), serde_json::json!("top"));
    let tmux_plan = tmux.reduce(&tmux_ctx).expect("tmux live_reload reduce");
    tmux_plan
        .validate_against(tmux.manifest())
        .expect("tmux live_reload plan validates");
    assert!(matches!(
        tmux_plan.reload.as_slice(),
        [ReloadAction::Command { program, args }]
            if program == "tmux" && args.first().map(String::as_str) == Some("source-file")
    ));

    // xresources run_xrdb command allowlist validation
    let xres = &plugins["kylver.xresources"];
    let mut xres_ctx = build_context("kylver", ThemeTone::Default);
    xres_ctx
        .settings
        .insert("run_xrdb".to_owned(), serde_json::json!(true));
    let xres_plan = xres.reduce(&xres_ctx).expect("xresources run_xrdb reduce");
    xres_plan
        .validate_against(xres.manifest())
        .expect("xresources run_xrdb plan validates");
    assert!(matches!(
        xres_plan.reload.as_slice(),
        [ReloadAction::Command { program, args }]
            if program == "xrdb" && args.first().map(String::as_str) == Some("-merge")
    ));
}

const FASTFETCH_ROWS: [&str; 12] = [
    "               ▄             ",
    "              ▟█▙            ",
    "             ▟███▙           ",
    "            ▟█▛▀██▙          ",
    "       ▄   ▟█▀   ▀█▙         ",
    "      ▟█▙ ▟█▀  ▄  ▀█▙        ",
    "     ▟███▟█▀  ▟█▙  ▀█▙  ▄    ",
    "    ▟█▀▝██▀  ▟███▙  ▀█▙▟█▙   ",
    "   ▟█▀  ▀   ▟█▀ ▀█▙  ▀██▀█▙  ",
    "  ▟█▀  ▄   ▟█▀   ▀█▙  ▀▀ ▀█▙ ",
    " ▟█▀ ▄█▀  ▟█▀     ▀█▙  ▀▙ ▀█▙",
    "▀▀  ▀▀   ▀▀         ▀▀  ▀▀ ▀▀",
];

const EVERFJORD_FASTFETCH_HEX: [&str; 12] = [
    "#D2DEE4", "#C7DAE4", "#BDD7E4", "#B2D3E3", "#A8D0E3", "#9DCCE3", "#93C8E3", "#88C5E2",
    "#7EC1E2", "#7AC0E2", "#7AC0E2", "#7AC0E2",
];

fn fastfetch_patch(plan: &SyncPlan) -> &serde_json::Map<String, serde_json::Value> {
    assert_eq!(plan.ops.len(), 1, "expected a single merge_json op");
    match &plan.ops[0] {
        SyncOp::MergeJson {
            path,
            patch,
            create_if_missing: true,
        } => {
            assert_eq!(path, "$XDG_CONFIG_HOME/fastfetch/config.jsonc");
            patch
        }
        other => panic!("expected create_if_missing merge_json for fastfetch, got {other:?}"),
    }
}

fn fastfetch_logo_lines(
    patch: &serde_json::Map<String, serde_json::Value>,
) -> Vec<(String, String)> {
    let logo = patch["logo"].as_object().expect("logo object");
    assert_eq!(logo["type"], "data-raw");
    assert_eq!(logo["padding"]["right"], 3);
    let source = logo["source"].as_str().expect("logo.source string");
    assert!(
        !source.ends_with('\n'),
        "logo.source must not append a trailing newline"
    );
    source
        .split('\n')
        .map(|line| {
            let rest = line
                .strip_prefix("\x1b[38;2;")
                .expect("logo row must start with 24-bit foreground escape")
                .strip_suffix("\x1b[0m")
                .expect("logo row must end with ANSI reset");
            let (rgb, glyphs) = rest.split_once('m').expect("missing SGR terminator");
            let mut parts = rgb.split(';');
            let r: u8 = parts.next().expect("red").parse().expect("red byte");
            let g: u8 = parts.next().expect("green").parse().expect("green byte");
            let b: u8 = parts.next().expect("blue").parse().expect("blue byte");
            assert!(parts.next().is_none(), "unexpected extra SGR params: {rgb}");
            (format!("#{r:02X}{g:02X}{b:02X}"), glyphs.to_owned())
        })
        .collect()
}

#[test]
fn fastfetch_logo_matches_everfjord_reference_and_layout_preset_is_opt_in() {
    let plugins = load_all_bundled_sync_plugins();
    let fastfetch = &plugins["kylver.fastfetch"];
    let manifest = fastfetch.manifest();
    assert_eq!(manifest.default_mode, SyncDefaultMode::OptIn);
    assert_eq!(
        manifest.defaults.get("use_layout_preset"),
        Some(&serde_json::json!(false))
    );

    let everfjord_ctx = build_context("everfjord", ThemeTone::Default);
    let everfjord_plan = fastfetch.reduce(&everfjord_ctx).expect("everfjord reduce");
    let patch = fastfetch_patch(&everfjord_plan);
    assert!(!patch.contains_key("modules"));
    assert_eq!(patch["display"]["brightColor"], false);

    let lines = fastfetch_logo_lines(patch);
    assert_eq!(lines.len(), 12);
    for (idx, (hex, glyphs)) in lines.iter().enumerate() {
        assert_eq!(glyphs.chars().count(), 29, "row {idx} must be 29 columns");
        assert_eq!(glyphs, FASTFETCH_ROWS[idx], "row {idx} glyphs mismatch");
        assert_eq!(
            hex, EVERFJORD_FASTFETCH_HEX[idx],
            "row {idx} Everfjord RGB mismatch"
        );
    }

    let light_ctx = build_context("kylver-light", ThemeTone::Default);
    let light_plan = fastfetch.reduce(&light_ctx).expect("light reduce");
    let light_patch = fastfetch_patch(&light_plan);
    let light_lines = fastfetch_logo_lines(light_patch);
    assert_eq!(light_lines.len(), 12);
    for (idx, ((dark_hex, dark_glyphs), (light_hex, light_glyphs))) in
        lines.iter().zip(light_lines.iter()).enumerate()
    {
        assert_eq!(dark_glyphs, light_glyphs, "row {idx} glyphs must not shift");
        assert_ne!(dark_hex, light_hex, "row {idx} gradient must recolor");
    }
    assert_ne!(
        patch["display"]["color"]["keys"],
        light_patch["display"]["color"]["keys"]
    );
    assert_ne!(
        patch["display"]["color"]["title"],
        light_patch["display"]["color"]["title"]
    );

    let mut preset_ctx = everfjord_ctx;
    preset_ctx.theme.name = "Everfjord\nTheme\x1b[31m".to_owned();
    preset_ctx
        .settings
        .insert("use_layout_preset".to_owned(), serde_json::json!(true));
    let preset_plan = fastfetch.reduce(&preset_ctx).expect("preset reduce");
    let preset_patch = fastfetch_patch(&preset_plan);
    let modules = preset_patch["modules"].as_array().expect("modules array");
    let expected_modules = serde_json::json!([
        "title",
        "separator",
        "os",
        { "type": "de", "key": "Desktop" },
        { "type": "wm", "key": "Session" },
        "shell",
        "terminal",
        { "type": "terminalfont", "key": "Font" },
        { "type": "custom", "key": "Theme", "format": "Everfjord Theme [31m" },
        "break",
        { "type": "colors", "symbol": "circle" },
    ]);
    assert_eq!(
        modules,
        expected_modules.as_array().expect("expected array")
    );
}
