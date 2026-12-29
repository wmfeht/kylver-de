// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn manual_edits_survive_managed_block_jsonc_toml_and_ini_merges() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    fx.write_plugin(&EDITORS);

    let (kitty_conf, zed_json, alacritty_toml, gtk_ini) = write_user_files(&fx);
    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default()
            .with_binary("kitty")
            .with_binary("zed"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    let report = svc.run(None, false, &inputs).expect("sync");
    assert!(
        report
            .targets
            .iter()
            .all(|t| t.status == SyncTargetState::Ok)
    );

    // 1. managed_block preserved user lines
    let kitty_out = fs::read_to_string(&kitty_conf).expect("read kitty.conf");
    assert_contains(
        &kitty_out,
        &[
            "# my header\nfont_size 14",
            "# BEGIN KYLVER SYNC kylver.kitty",
            "include kylver-theme.conf",
            "# END KYLVER SYNC kylver.kitty",
        ],
    );

    // 2. JSONC comments, trailing commas, and unrelated keys survived intact
    let zed_raw = fs::read_to_string(&zed_json).expect("read zed");
    assert_contains(
        &zed_raw,
        &[
            "// User JSONC comment with https://example.com URL inside string below",
            "/* Block comment */",
        ],
    );
    let zed_out: serde_json::Value =
        serde_json::from_str(&strip_jsonc_comments_and_trailing_commas(&zed_raw).expect("strip"))
            .expect("valid json");
    assert_eq!(zed_out["vim_mode"], true);
    assert_eq!(zed_out["user_url"], "https://example.com//keep");
    let theme = &zed_out["theme"];
    assert_eq!(theme["light"], "My Custom Light");
    assert_eq!(theme["dark"], "Kylver-default");

    // 3. TOML comments & unrelated tables/keys survived intact
    let alac_out = fs::read_to_string(&alacritty_toml).expect("read alacritty");
    assert_contains(
        &alac_out,
        &[
            "# User top comment",
            "# keep this inline comment",
            "# bg comment",
            "foreground = \"#eeeeee\"",
            &inputs.tokens.surface.base.to_string(),
        ],
    );

    // 4. INI comments, unrelated keys, and unrelated sections survived intact
    let gtk_out = fs::read_to_string(&gtk_ini).expect("read gtk");
    assert_contains(
        &gtk_out,
        &[
            "# GTK user comment",
            "gtk-icon-theme-name = Papirus",
            "gtk-application-prefer-dark-theme = true",
            "gtk-cursor-theme-size = 24",
            "[CustomSection]\nkeep_me = yes",
        ],
    );
}

fn write_user_files(fx: &TestFixture) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let cfg = fx.xdg.config_home().expect("cfg");
    fs::create_dir_all(cfg.join("kitty")).expect("mkdir kitty");
    fs::create_dir_all(cfg.join("zed")).expect("mkdir zed");
    fs::create_dir_all(cfg.join("alacritty")).expect("mkdir alacritty");
    fs::create_dir_all(cfg.join("gtk-3.0")).expect("mkdir gtk-3.0");

    let kitty_conf = cfg.join("kitty/kitty.conf");
    fs::write(&kitty_conf, "# my header\nfont_size 14\n").expect("write kitty.conf");

    let zed_json = cfg.join("zed/settings.json");
    fs::write(
        &zed_json,
        r#"{
  // User JSONC comment with https://example.com URL inside string below
  "user_url": "https://example.com//keep",
  /* Block comment */
  "vim_mode": true,
  "theme": {
    "light": "My Custom Light",
  },
}
"#,
    )
    .expect("write zed settings.json");

    let alacritty_toml = cfg.join("alacritty/alacritty.toml");
    fs::write(
        &alacritty_toml,
        r##"# User top comment
[font]
size = 13.0 # keep this inline comment

[colors.primary]
background = "#000000" # bg comment
foreground = "#eeeeee"
"##,
    )
    .expect("write alacritty.toml");

    let gtk_ini = cfg.join("gtk-3.0/settings.ini");
    fs::write(
            &gtk_ini,
            "# GTK user comment\n[Settings]\ngtk-icon-theme-name = Papirus\ngtk-application-prefer-dark-theme = false\n\n[CustomSection]\nkeep_me = yes\n",
        )
        .expect("write settings.ini");

    (kitty_conf, zed_json, alacritty_toml, gtk_ini)
}

#[test]
fn patchers_handle_idempotency_and_null_key_removals() {
    let orig = "a = 1\n";
    let once = apply_managed_block(
        orig,
        "kylver.test",
        "#",
        "include x",
        kylver_luau::ManagedBlockPlacement::Bottom,
    )
    .expect("apply managed block 1");
    let twice = apply_managed_block(
        &once,
        "kylver.test",
        "#",
        "include x",
        kylver_luau::ManagedBlockPlacement::Bottom,
    )
    .expect("apply managed block 2");
    assert_eq!(once, twice);
    assert_eq!(
        strip_managed_block(&once, "kylver.test", "#").expect("strip managed block"),
        orig
    );

    let mut json_patch = serde_json::Map::new();
    json_patch.insert("remove_me".to_owned(), serde_json::Value::Null);
    json_patch.insert("keep_new".to_owned(), serde_json::json!(42));
    let merged_json = apply_json_merge(
        Some(r#"{ "remove_me": true, "untouched": "yes" }"#),
        &json_patch,
    )
    .expect("merge json");
    let parsed_json: serde_json::Value = serde_json::from_str(&merged_json).expect("valid json");
    assert!(parsed_json.get("remove_me").is_none());
    assert_eq!(parsed_json["untouched"], "yes");
    assert_eq!(parsed_json["keep_new"], 42);

    let mut toml_patch = serde_json::Map::new();
    toml_patch.insert("drop_key".to_owned(), serde_json::Value::Null);
    toml_patch.insert("kept".to_owned(), serde_json::json!("updated"));
    let merged_toml = apply_toml_merge(
        Some("# top comment\ndrop_key = 1\nkept = \"old\" # inline\n"),
        &toml_patch,
        &[],
    )
    .expect("merge toml");
    assert_contains(&merged_toml, &["# top comment", "# inline"]);
    assert!(!merged_toml.contains("drop_key"));
    assert!(merged_toml.contains("kept = \"updated\""));
}

#[test]
fn blocker2_and_4_css_block_comments_top_placement_and_malformed_marker_protection() {
    let orig_css = "window {\n  color: red;\n}\n";
    let once = apply_managed_block(
        orig_css,
        "kylver.gtk4",
        "/*",
        "@import url(\"kylver-colors.css\");",
        kylver_luau::ManagedBlockPlacement::Top,
    )
    .expect("apply top css block");

    assert!(
        once.starts_with("/* BEGIN KYLVER SYNC kylver.gtk4 */\n"),
        "expected CSS block comment at line 0, got:\n{once}"
    );
    assert!(once.contains("/* END KYLVER SYNC kylver.gtk4 */\n"));
    assert!(once.ends_with(orig_css));

    let twice = apply_managed_block(
        &once,
        "kylver.gtk4",
        "/*",
        "@import url(\"kylver-colors.css\");",
        kylver_luau::ManagedBlockPlacement::Top,
    )
    .expect("idempotent top css block");
    assert_eq!(once, twice);

    let stripped = strip_managed_block(&once, "kylver.gtk4", "/*").expect("strip css block");
    assert_eq!(stripped, orig_css);

    // Malformed marker cases must fail loudly in both apply and strip.
    let malformed_cases = [
        // Orphaned BEGIN (no END)
        "# BEGIN KYLVER SYNC kylver.bad\ninclude theme.conf\nuser_setting = 1\n",
        // Stray END without BEGIN
        "user_setting = 1\n# END KYLVER SYNC kylver.bad\n",
        // Reversed END before BEGIN
        "# END KYLVER SYNC kylver.bad\n# BEGIN KYLVER SYNC kylver.bad\n",
        // Duplicate BEGIN
        "# BEGIN KYLVER SYNC kylver.bad\na\n# END KYLVER SYNC kylver.bad\n# BEGIN KYLVER SYNC kylver.bad\nb\n# END KYLVER SYNC kylver.bad\n",
    ];
    for case in malformed_cases {
        let apply_err = apply_managed_block(
            case,
            "kylver.bad",
            "#",
            "x",
            kylver_luau::ManagedBlockPlacement::Bottom,
        )
        .expect_err("malformed markers must error on apply");
        assert!(matches!(apply_err, ServiceError::InvalidArgs(_)));

        let strip_err = strip_managed_block(case, "kylver.bad", "#")
            .expect_err("malformed markers must error on strip");
        assert!(matches!(strip_err, ServiceError::InvalidArgs(_)));
    }

    // End-to-end: SyncService must report Error and never corrupt a file with orphaned BEGIN.
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    let kitty_conf = fx.xdg.config_home().expect("cfg").join("kitty/kitty.conf");
    fs::create_dir_all(kitty_conf.parent().expect("parent")).expect("mkdir kitty");
    let corrupted = "# user header\n# BEGIN KYLVER SYNC kylver.kitty\nfont_size 14\n";
    fs::write(&kitty_conf, corrupted).expect("write corrupted");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(MockDetectEnv::default().with_binary("kitty"), reloader);
    let report = svc
        .run(None, true, &SyncRuntimeInputs::default())
        .expect("run");
    assert_eq!(report.targets[0].status, SyncTargetState::Error);
    assert_eq!(
        fs::read_to_string(&kitty_conf).expect("read"),
        corrupted,
        "malformed managed-block file must remain untouched"
    );
}

#[test]
fn blocker3_and_edge21_toml_append_arrays_and_null_only_table_patch() {
    let existing = "\
# User alacritty config
[general]
import = [\"~/.config/alacritty/custom.toml\", \"~/.config/alacritty/fonts.toml\"]

[window]
opacity = 0.95
";
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({
            "general": {
                "import": ["~/.config/alacritty/kylver-theme.toml"]
            },
            "ghost": {
                "drop_me": null
            }
        }))
        .expect("patch map");
    let append = vec!["general.import".to_owned()];

    let merged_once = apply_toml_merge(Some(existing), &patch, &append).expect("merge 1");
    assert_contains(
        &merged_once,
        &[
            "# User alacritty config",
            "~/.config/alacritty/custom.toml",
            "~/.config/alacritty/fonts.toml",
            "~/.config/alacritty/kylver-theme.toml",
        ],
    );
    // EDGE-CASE-21: null-only patch on a non-existent table must NOT create an empty `[ghost]` section!
    assert!(
        !merged_once.contains("[ghost]"),
        "unexpected empty [ghost] section:\n{merged_once}"
    );

    // Idempotent second merge must not duplicate kylver-theme.toml.
    let merged_twice = apply_toml_merge(Some(&merged_once), &patch, &append).expect("merge 2");
    assert_eq!(merged_once, merged_twice);
    assert_eq!(merged_twice.matches("kylver-theme.toml").count(), 1);
}

#[test]
fn edge16_20_22_proc_euid_check_ini_inline_section_comments_and_unterminated_jsonc_block() {
    // EDGE-CASE-16: reject setuid process where real UID matches 1000 but effective UID is 0!
    let tmp = TempDir::new().expect("tempdir");
    let proc_root = tmp.path();
    fs::create_dir_all(proc_root.join("2001")).expect("mkdir 2001");
    fs::write(proc_root.join("2001/comm"), "kitty\n").expect("comm");
    fs::write(proc_root.join("2001/status"), "Uid:\t1000\t0\t0\t0\n").expect("status");

    fs::create_dir_all(proc_root.join("2002")).expect("mkdir 2002");
    fs::write(proc_root.join("2002/comm"), "kitty\n").expect("comm");
    fs::write(
        proc_root.join("2002/status"),
        "Uid:\t1000\t1000\t1000\t1000\n",
    )
    .expect("status");

    let pids = find_matching_pids_with_uids_in(proc_root, "kitty", 1000, 1000, 9999).expect("scan");
    assert_eq!(pids, vec![2002]);

    // EDGE-CASE-20: INI section header with trailing inline comment is updated in place!
    let ini_input = "[Settings] # gtk3 defaults\ngtk-theme-name=Old\n";
    let mut settings_map = BTreeMap::new();
    settings_map.insert(
        "gtk-theme-name".to_owned(),
        SyncScalar::String("Kylver".to_owned()),
    );
    let mut sections = BTreeMap::new();
    sections.insert("Settings".to_owned(), settings_map);
    let merged_ini = apply_ini_merge(Some(ini_input), &sections);
    assert_eq!(merged_ini.matches("[Settings]").count(), 1);
    assert!(merged_ini.contains("[Settings] # gtk3 defaults"));
    assert!(merged_ini.contains("gtk-theme-name=Kylver"));

    // EDGE-CASE-22: unterminated JSONC `/*` block comment returns Config error!
    let err = strip_jsonc_comments_and_trailing_commas("{\n  /* unterminated\n  \"a\": 1\n}")
        .expect_err("unterminated block comment must error");
    assert!(matches!(err, ServiceError::Config(_)));
}

#[test]
fn jsonc_merge_preserves_comments_indentation_key_order_and_trailing_commas() {
    let original = "\
{
    // Header explanation for unrelated option
    \"editor.tabSize\": 4,
    /* Block comment explaining current theme */
    \"workbench.colorTheme\": \"Old Theme\",
    \"workbench.colorCustomizations\": {
        // Keep this customization note
        \"editor.lineHighlightBackground\": \"#112233\",
    },
    \"files.autoSave\": \"afterDelay\", // inline note
}
";
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({
            "workbench.colorTheme": "Kylver Dark",
            "workbench.colorCustomizations": {
                "editor.background": "#101010"
            },
            "editor.fontSize": 13,
            "absent.nested": {
                "remove_only": null
            }
        }))
        .expect("patch map");

    let merged_once = apply_json_merge(Some(original), &patch).expect("merge jsonc");
    assert_contains(
        &merged_once,
        &[
            "// Header explanation for unrelated option",
            "    \"editor.tabSize\": 4,",
            "/* Block comment explaining current theme */",
            "    \"workbench.colorTheme\": \"Kylver Dark\",",
            "// Keep this customization note",
            "        \"editor.lineHighlightBackground\": \"#112233\",",
            "        \"editor.background\": \"#101010\",",
            "    \"files.autoSave\": \"afterDelay\", // inline note",
            "    \"editor.fontSize\": 13,",
        ],
    );
    assert!(!merged_once.contains("absent.nested"));
    assert!(!merged_once.contains("Old Theme"));

    let tab_pos = merged_once.find("\"editor.tabSize\"").expect("tabSize");
    let theme_pos = merged_once
        .find("\"workbench.colorTheme\"")
        .expect("colorTheme");
    let autosave_pos = merged_once.find("\"files.autoSave\"").expect("autoSave");
    let fontsize_pos = merged_once.find("\"editor.fontSize\"").expect("fontSize");
    assert!(tab_pos < theme_pos && theme_pos < autosave_pos && autosave_pos < fontsize_pos);

    let merged_twice = apply_json_merge(Some(&merged_once), &patch).expect("idempotent merge");
    assert_eq!(merged_once, merged_twice);

    let owned = collect_json_owned_keys(Some(original), &patch).expect("collect owned");
    let KeyRevertOutcome::Patched(reverted) = revert_json_keys(&merged_once, &owned) else {
        panic!("expected Patched revert outcome");
    };
    assert_contains(
        &reverted,
        &[
            "// Header explanation for unrelated option",
            "/* Block comment explaining current theme */",
            "// Keep this customization note",
            "// inline note",
            "\"workbench.colorTheme\": \"Old Theme\"",
            "\"editor.lineHighlightBackground\": \"#112233\"",
        ],
    );
    assert!(!reverted.contains("\"editor.fontSize\""));
    assert!(!reverted.contains("\"editor.background\""));
}

#[test]
fn jsonc_merge_preserves_bom_and_handles_line_comment_before_append_and_null_removal() {
    let original =
        "\u{feff}{\n  \"keep\": true, // keep this\n  \"drop\": 1\n  // trailing note\n}\n";
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({
            "drop": null,
            "added": "value"
        }))
        .expect("patch map");

    let merged = apply_json_merge(Some(original), &patch).expect("merge with bom");
    assert!(merged.starts_with('\u{feff}'));
    assert_contains(
        &merged,
        &[
            "\"keep\": true, // keep this",
            "// trailing note",
            "\"added\": \"value\"",
        ],
    );
    assert!(!merged.contains("\"drop\""));
    let parsed: serde_json::Value = serde_json::from_str(
        &strip_jsonc_comments_and_trailing_commas(&merged).expect("valid jsonc after merge"),
    )
    .expect("valid json");
    assert_eq!(
        parsed,
        serde_json::json!({ "keep": true, "added": "value" })
    );

    let last_comment_input = "{\n  \"a\": 1 // last prop comment\n}\n";
    let append_patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({ "b": 2 })).expect("patch");
    let appended = apply_json_merge(Some(last_comment_input), &append_patch).expect("append");
    assert_contains(&appended, &["// last prop comment", "\"b\": 2"]);
    let appended_parsed: serde_json::Value = serde_json::from_str(
        &strip_jsonc_comments_and_trailing_commas(&appended).expect("valid jsonc after append"),
    )
    .expect("valid json");
    assert_eq!(appended_parsed, serde_json::json!({ "a": 1, "b": 2 }));
}

#[test]
fn jsonc_merge_and_sync_fail_loudly_on_invalid_jsonc_without_modifying_file() {
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({ "workbench.colorTheme": "Kylver" }))
            .expect("patch");
    let invalid_cases = [
        "{\n  /* unterminated block comment\n  \"a\": 1\n}\n",
        "{\n  \"a\": 1\n  \"b\": 2\n}\n",
        "{\n  'a': 1\n}\n",
        "{\n  a: 1\n}\n",
        "{\n  \"a\": 1\n",
        "{\"a\": 1} trailing\n",
        "[1, 2, 3]\n",
        "// comment only\n",
    ];
    for case in invalid_cases {
        let err = apply_json_merge(Some(case), &patch).expect_err("invalid jsonc must fail");
        assert!(
            matches!(err, ServiceError::Config(_)),
            "expected Config error for {case:?}, got {err:?}"
        );
    }

    let fx = TestFixture::new();
    fx.write_plugin(&EDITORS);
    let zed_json = fx.xdg.config_home().expect("cfg").join("zed/settings.json");
    fs::create_dir_all(zed_json.parent().expect("parent")).expect("mkdir zed");
    let broken = "{\n  // keep user file untouched\n  \"a\": 1\n  \"b\": 2\n}\n";
    fs::write(&zed_json, broken).expect("write broken jsonc");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(MockDetectEnv::default().with_binary("zed"), reloader);
    let report = svc
        .run(None, true, &SyncRuntimeInputs::default())
        .expect("run");
    assert_eq!(report.targets[0].status, SyncTargetState::Error);
    assert_eq!(
        fs::read_to_string(&zed_json).expect("read"),
        broken,
        "invalid JSONC file must remain untouched"
    );
}

#[test]
fn jsonc_revert_preserves_comments_when_all_properties_are_removed() {
    let original = "{\n  // keep me\n}\n";
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({ "workbench.colorTheme": "Kylver" }))
            .expect("patch");
    let owned = collect_json_owned_keys(Some(original), &patch).expect("collect");
    let merged = apply_json_merge(Some(original), &patch).expect("merge");
    let KeyRevertOutcome::Patched(reverted) = revert_json_keys(&merged, &owned) else {
        panic!("expected Patched outcome preserving comment");
    };
    assert!(reverted.contains("// keep me"));
    assert!(!reverted.contains("workbench.colorTheme"));
}

#[test]
fn jsonc_merge_and_revert_handle_ansi_escapes_and_scalar_to_object_transitions() {
    let original = "\
{
  // Keep user logo setting
  \"logo\": \"none\",
  \"modules\": [
    /* custom module comment */
    { \"type\": \"custom\", \"format\": \"hello\" },
  ],
}
";
    let logo_source = "\x1b[38;2;210;222;228m               ▄             \x1b[0m";
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({
            "logo": {
                "type": "data-raw",
                "source": logo_source,
                "padding": { "right": 3 }
            }
        }))
        .expect("patch");
    let owned = collect_json_owned_keys(Some(original), &patch).expect("collect");
    let merged_once = apply_json_merge(Some(original), &patch).expect("merge once");
    let merged_twice = apply_json_merge(Some(&merged_once), &patch).expect("merge twice");
    assert_eq!(merged_once, merged_twice);
    assert_contains(
        &merged_once,
        &[
            "// Keep user logo setting",
            "/* custom module comment */",
            "\"data-raw\"",
        ],
    );
    let parsed: serde_json::Value = serde_json::from_str(
        &strip_jsonc_comments_and_trailing_commas(&merged_once).expect("strip merged"),
    )
    .expect("valid json");
    assert_eq!(parsed["logo"]["source"], logo_source);

    let after_edit = merged_once.replace("\"hello\"", "\"updated\"");
    let KeyRevertOutcome::Patched(reverted) = revert_json_keys(&after_edit, &owned) else {
        panic!("expected Patched revert outcome");
    };
    assert_contains(
        &reverted,
        &[
            "// Keep user logo setting",
            "/* custom module comment */",
            "\"logo\": \"none\"",
            "\"updated\"",
        ],
    );
}
