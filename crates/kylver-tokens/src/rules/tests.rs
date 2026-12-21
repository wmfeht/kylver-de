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
