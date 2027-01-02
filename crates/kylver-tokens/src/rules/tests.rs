// SPDX-License-Identifier: MIT

use std::fs;

use super::*;
use crate::paths::{RULES_DIR_ENV_VAR, SYSTEM_RULES_DIR, XdgEnv, default_rules_dirs_with_env};

#[test]
fn parses_full_composable_rule_and_defaults_id_from_filename() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sys_dir = tmp.path().join("sys");
    fs::create_dir_all(&sys_dir).expect("mkdir sys");
    let rule_path = sys_dir.join("foot-glass.toml");
    fs::write(
        &rule_path,
        r#"
[rule]
label = "Foot Terminal"
priority = 10

[match]
app_id = { mode = "exact", value = "foot" }
title = { mode = "glob", value = "*nvim*" }
output = "dell-u2723qe-a1b2"
dialog = false
modal = false

[placement]
floating = true
centered = true
workspace = 2
initial_size = [960, 720]

[transparency]
mode = "compositor"
opacity = 0.88
unfocused_multiplier = 0.92
blur = true

[hdr]
[hdr.sdr]
paper_white_nits = 220.0
"#,
    )
    .expect("write rule");

    let (rules, errors) = discover_rules_in_dirs(&[sys_dir], None);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    assert_eq!(rules.len(), 1);
    let rule = &rules[0];
    assert_eq!(rule.id(), "foot-glass");
    assert_eq!(rule.filename, "foot-glass.toml");
    assert_eq!(rule.layer, RuleSourceLayer::System);
    assert!(rule.enabled());
    assert_eq!(rule.priority(), 10);
    assert_eq!(rule.config.matcher.specificity_tier(), 5);
    assert!(rule.config.matcher.is_output_scoped());

    let placement = rule.config.placement.as_ref().expect("placement");
    assert_eq!(placement.floating, Some(true));
    assert_eq!(placement.centered, Some(true));
    assert_eq!(placement.workspace, Some(2));
    assert_eq!(placement.initial_size, Some([960, 720]));

    let transparency = rule.config.transparency.as_ref().expect("transparency");
    assert_eq!(transparency.mode, Some(TransparencyMode::Compositor));
    assert_eq!(transparency.opacity, Some(0.88));
    assert!(transparency.fullscreen_exempt);
    assert_eq!(transparency.blur, Some(true));
    assert!(rule.config.hdr.is_some());
}

#[test]
fn layered_override_and_enabled_false_suppression_work_by_filename() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sys_dir = tmp.path().join("sys");
    let user_dir = tmp.path().join("user");
    fs::create_dir_all(&sys_dir).expect("mkdir sys");
    fs::create_dir_all(&user_dir).expect("mkdir user");

    fs::write(
        sys_dir.join("portal-gtk.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "xdg-desktop-portal-gtk" }

[placement]
floating = true
centered = true
"#,
    )
    .expect("write sys portal");
    fs::write(
        sys_dir.join("keep-me.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "keep-me" }

[placement]
floating = true
"#,
    )
    .expect("write sys keep");
    fs::write(
        user_dir.join("portal-gtk.toml"),
        r#"
[rule]
enabled = false

[match]
app_id = { mode = "exact", value = "xdg-desktop-portal-gtk" }
"#,
    )
    .expect("write user override");
    fs::write(user_dir.join(".hidden.toml"), "invalid").expect("write hidden");
    fs::write(user_dir.join("notes.txt"), "not a rule").expect("write txt");
    fs::write(user_dir.join("broken.toml"), "[rule\nnot valid").expect("write broken");

    let (rules, errors) = discover_rules_in_dirs(&[sys_dir, user_dir.clone()], Some(&user_dir));
    assert_eq!(errors.len(), 1);
    assert!(errors[0].path.ends_with("broken.toml"));
    assert_eq!(rules.len(), 2);

    let keep = rules
        .iter()
        .find(|r| r.filename == "keep-me.toml")
        .expect("keep");
    assert_eq!(keep.layer, RuleSourceLayer::System);
    assert!(keep.enabled());

    let portal = rules
        .iter()
        .find(|r| r.filename == "portal-gtk.toml")
        .expect("portal");
    assert_eq!(portal.layer, RuleSourceLayer::User);
    assert!(!portal.enabled());
    assert!(portal.config.placement.is_none());
}

#[test]
fn store_reload_picks_up_user_rule_changes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_dir = tmp.path().join("rules");
    fs::create_dir_all(&user_dir).expect("mkdir rules");

    let mut store = WindowRuleStore::load_from_dirs(vec![user_dir.clone()], Some(user_dir.clone()));
    assert!(store.rules().is_empty());

    fs::write(
        user_dir.join("custom.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "org.example.Dialog" }

[placement]
floating = true
"#,
    )
    .expect("write custom");

    let errs = store.reload();
    assert!(errs.is_empty());
    assert_eq!(store.rules().len(), 1);
    assert_eq!(store.rules()[0].id(), "custom");
}

#[test]
fn default_rules_dirs_follows_layered_precedence() {
    assert_eq!(SYSTEM_RULES_DIR, "/usr/share/kylver/rules");
    assert_eq!(RULES_DIR_ENV_VAR, "KYLVER_RULES_DIR");

    let env = XdgEnv {
        home: Some(PathBuf::from("/home/alice")),
        xdg_config_home: Some(PathBuf::from("/home/alice/.config")),
        xdg_data_dirs: Some("/usr/local/share:/usr/share".to_owned()),
        exe_dir: Some(PathBuf::from("/work/kylver-de/target/debug")),
        cwd: Some(PathBuf::from("/work/kylver-de")),
        ..XdgEnv::default()
    };

    assert_eq!(
        default_rules_dirs_with_env(&env, Some(Path::new("/env/rules")), None),
        vec![
            PathBuf::from("/usr/share/kylver/rules"),
            PathBuf::from("/usr/local/share/kylver/rules"),
            PathBuf::from("/work/kylver-de/target/share/kylver/rules"),
            PathBuf::from("/home/alice/.local/share/kylver/rules"),
            PathBuf::from("/work/kylver-de/rules"),
            PathBuf::from("/env/rules"),
            PathBuf::from("/home/alice/.config/kylver/rules"),
        ]
    );
}

#[test]
fn discover_rules_normalizes_user_dir_lexically() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_dir = tmp.path().join("rules");
    std::fs::create_dir_all(&user_dir).expect("mkdir");
    std::fs::write(
        user_dir.join("override.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "org.example.App" }

[placement]
floating = true
"#,
    )
    .expect("write rule");
    let unnormalized = user_dir.join("..").join("rules");
    let (rules, errors) = discover_rules_in_dirs(&[user_dir], Some(&unnormalized));
    assert!(errors.is_empty());
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].layer, RuleSourceLayer::User);
}

#[test]
fn sanitize_rule_id_rejects_traversal_and_hidden_names() {
    assert_eq!(sanitize_rule_id("foot-glass").expect("valid"), "foot-glass");
    assert_eq!(
        sanitize_rule_id("foot_glass.toml").expect("strip ext"),
        "foot_glass"
    );
    for bad in ["", " ", ".hidden", "../evil", "a/b", "a\\b", "bad name"] {
        assert!(
            sanitize_rule_id(bad).is_err(),
            "expected '{bad}' to be rejected"
        );
    }
}

#[test]
fn upsert_and_clear_transparency_preserve_siblings_and_delete_when_empty() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sys_dir = tmp.path().join("sys");
    let user_dir = tmp.path().join("user");
    fs::create_dir_all(&sys_dir).expect("mkdir sys");
    fs::create_dir_all(&user_dir).expect("mkdir user");
    let dirs = vec![sys_dir.clone(), user_dir.clone()];

    fs::write(
        user_dir.join("mixed.toml"),
        r#"
[rule]
id = "mixed"
label = "Mixed Rule"

[match]
app_id = { mode = "exact", value = "org.example.Mixed" }

[placement]
floating = true
centered = true

[hdr]
[hdr.sdr]
paper_white_nits = 240.0
"#,
    )
    .expect("write mixed");

    let upsert = TransparencyRuleUpsert {
        id: "mixed".to_owned(),
        label: None,
        priority: None,
        enabled: Some(true),
        matcher: None,
        transparency: TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(0.85),
            unfocused_multiplier: Some(0.9),
            blur: Some(true),
            fullscreen_exempt: true,
        },
    };
    let out = upsert_transparency_rule(&dirs, &user_dir, &upsert).expect("upsert mixed");
    assert_eq!(out.kind, RuleMutationKind::WroteUserFile);

    let (loaded, errs) = discover_rules_in_dirs(&dirs, Some(&user_dir));
    assert!(errs.is_empty());
    let mixed = loaded.iter().find(|r| r.id() == "mixed").expect("mixed");
    assert!(mixed.config.placement.is_some());
    assert!(mixed.config.hdr.is_some());
    assert_eq!(
        mixed.config.transparency.as_ref().and_then(|t| t.opacity),
        Some(0.85)
    );

    let cleared = clear_transparency_rule(&dirs, &user_dir, "mixed").expect("clear mixed");
    assert_eq!(cleared.kind, RuleMutationKind::WroteUserFile);
    assert!(user_dir.join("mixed.toml").is_file());
    let (after_clear, errs) = discover_rules_in_dirs(&dirs, Some(&user_dir));
    assert!(errs.is_empty());
    let mixed = after_clear
        .iter()
        .find(|r| r.id() == "mixed")
        .expect("mixed retained");
    assert!(mixed.config.transparency.is_none());
    assert!(mixed.config.placement.is_some());
    assert!(mixed.config.hdr.is_some());

    let user_only = TransparencyRuleUpsert {
        id: "foot-glass".to_owned(),
        label: Some("Foot".to_owned()),
        priority: Some(5),
        enabled: Some(true),
        matcher: Some(WindowRuleMatch {
            app_id: Some(MatchPattern::Exact("foot".to_owned())),
            ..WindowRuleMatch::default()
        }),
        transparency: TransparencyRuleSection {
            mode: Some(TransparencyMode::Native),
            opacity: None,
            unfocused_multiplier: None,
            blur: Some(true),
            fullscreen_exempt: true,
        },
    };
    upsert_transparency_rule(&dirs, &user_dir, &user_only).expect("upsert user-only");
    assert!(user_dir.join("foot-glass.toml").is_file());
    let removed = clear_transparency_rule(&dirs, &user_dir, "foot-glass").expect("clear user-only");
    assert_eq!(removed.kind, RuleMutationKind::RemovedUserFile);
    assert!(!user_dir.join("foot-glass.toml").exists());
}

#[test]
fn clearing_or_suppressing_bundled_rules_writes_enabled_false_override() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sys_dir = tmp.path().join("sys");
    let user_dir = tmp.path().join("user");
    fs::create_dir_all(&sys_dir).expect("mkdir sys");
    fs::create_dir_all(&user_dir).expect("mkdir user");
    let dirs = vec![sys_dir.clone(), user_dir.clone()];

    fs::write(
        sys_dir.join("sys-glass.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "kitty" }

[transparency]
opacity = 0.9
blur = true
"#,
    )
    .expect("write sys-glass");
    fs::write(
        sys_dir.join("sys-mixed.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "com.example.Mixed" }

[placement]
floating = true

[transparency]
opacity = 0.85
"#,
    )
    .expect("write sys-mixed");

    let suppressed =
        clear_transparency_rule(&dirs, &user_dir, "sys-glass").expect("clear sys-glass");
    assert_eq!(suppressed.kind, RuleMutationKind::SuppressedSystemRule);
    let (rules, errs) = discover_rules_in_dirs(&dirs, Some(&user_dir));
    assert!(errs.is_empty());
    let sys_glass = rules.iter().find(|r| r.id() == "sys-glass").expect("rule");
    assert!(!sys_glass.enabled());
    assert_eq!(sys_glass.layer, RuleSourceLayer::User);

    let cleared_mixed =
        clear_transparency_rule(&dirs, &user_dir, "sys-mixed").expect("clear sys-mixed");
    assert_eq!(cleared_mixed.kind, RuleMutationKind::WroteUserFile);
    let (rules, errs) = discover_rules_in_dirs(&dirs, Some(&user_dir));
    assert!(errs.is_empty());
    let sys_mixed = rules.iter().find(|r| r.id() == "sys-mixed").expect("rule");
    assert!(sys_mixed.enabled());
    assert!(sys_mixed.config.placement.is_some());
    assert!(sys_mixed.config.transparency.is_none());

    let explicit_suppress = suppress_rule(&dirs, &user_dir, "sys-mixed").expect("suppress");
    assert_eq!(
        explicit_suppress.kind,
        RuleMutationKind::SuppressedSystemRule
    );
    let (rules, _) = discover_rules_in_dirs(&dirs, Some(&user_dir));
    assert!(
        !rules
            .iter()
            .find(|r| r.id() == "sys-mixed")
            .expect("r")
            .enabled()
    );
}

#[test]
fn parses_tag_only_rule_and_reports_tag_specificity_tier() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sys_dir = tmp.path().join("sys");
    fs::create_dir_all(&sys_dir).expect("mkdir sys");
    fs::write(
        sys_dir.join("pip-exact.toml"),
        r#"
[match]
tag = { mode = "exact", value = "picture-in-picture" }

[placement]
floating = true
"#,
    )
    .expect("write exact");
    fs::write(
        sys_dir.join("pip-glob.toml"),
        r#"
[match]
tag = { mode = "glob", value = "pip*" }

[placement]
floating = true
"#,
    )
    .expect("write glob");

    let (rules, errors) = discover_rules_in_dirs(&[sys_dir], None);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    assert_eq!(rules.len(), 2);

    let exact = rules.iter().find(|r| r.id() == "pip-exact").expect("exact");
    assert!(exact.config.matcher.has_criterion());
    assert_eq!(exact.config.matcher.specificity_tier(), 0);
    assert_eq!(exact.config.matcher.tag_specificity_tier(), 2);
    assert_eq!(
        exact.config.matcher.tag,
        Some(MatchPattern::Exact("picture-in-picture".to_owned()))
    );

    let glob = rules.iter().find(|r| r.id() == "pip-glob").expect("glob");
    assert!(glob.config.matcher.has_criterion());
    assert_eq!(glob.config.matcher.specificity_tier(), 0);
    assert_eq!(glob.config.matcher.tag_specificity_tier(), 1);
    assert_eq!(
        glob.config.matcher.tag,
        Some(MatchPattern::Glob("pip*".to_owned()))
    );

    let empty = WindowRuleMatch::default();
    assert!(!empty.has_criterion());
    assert_eq!(empty.tag_specificity_tier(), 0);
    let serialized = toml::to_string(&empty).expect("serialize empty matcher");
    assert!(!serialized.contains("tag"));
}

#[test]
fn user_source_layer_outranks_system_after_load_and_reload() {
    assert!(RuleSourceLayer::User > RuleSourceLayer::System);

    let tmp = tempfile::tempdir().expect("tempdir");
    let sys_dir = tmp.path().join("sys");
    let user_dir = tmp.path().join("user");
    fs::create_dir_all(&sys_dir).expect("mkdir sys");
    fs::create_dir_all(&user_dir).expect("mkdir user");
    let body = "[match]\ndialog = true\n\n[placement]\nfloating = true\n";
    fs::write(sys_dir.join("a.toml"), body).expect("write sys");
    fs::write(user_dir.join("b.toml"), body).expect("write user");

    let mut store =
        WindowRuleStore::load_from_dirs(vec![sys_dir, user_dir.clone()], Some(user_dir.clone()));
    let layers =
        |store: &WindowRuleStore| store.rules().iter().map(|r| r.layer).collect::<Vec<_>>();
    assert_eq!(
        layers(&store),
        [RuleSourceLayer::System, RuleSourceLayer::User]
    );

    fs::write(user_dir.join("a.toml"), body).expect("write override");
    assert!(store.reload().is_empty());
    assert_eq!(
        layers(&store),
        [RuleSourceLayer::User, RuleSourceLayer::User]
    );
}
