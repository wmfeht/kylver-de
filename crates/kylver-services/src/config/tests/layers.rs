// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn load_layered_deep_merges_system_and_user_overrides() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_path = dir.path().join("usr/share/kylver/shell.toml");
    let local_path = dir.path().join("home/.local/share/kylver/shell.toml");
    let user_path = dir.path().join("home/.config/kylver/shell.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(local_path.parent().expect("local parent")).expect("mkdir local");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

    fs::write(
        &sys_path,
        r#"
[bar]
floating = true
background = "glassy"

[idle]
lock_secs = 600

[extensions.settings."kylver.clock"]
format_24h = true
show_seconds = true
"#,
    )
    .expect("write sys shell.toml");

    fs::write(
        &local_path,
        r#"
[launcher]
max_recent = 14

[extensions.settings."kylver.clock"]
show_seconds = false
"#,
    )
    .expect("write local shell.toml");

    fs::write(
        &user_path,
        r#"
[bar]
position = "bottom"
"#,
    )
    .expect("write user shell.toml");

    let missing_path = dir.path().join("usr/local/share/kylver/shell.toml");
    let merged = ShellConfig::load_layered(&[sys_path, missing_path, local_path, user_path])
        .expect("load_layered must succeed");

    assert_retained_system_defaults(&merged);
    // Local data layer survives and deep-merges nested extension settings:
    assert_eq!(merged.launcher.max_recent, 14);
    assert_eq!(
        merged.extensions.extension_settings_json("kylver.clock"),
        serde_json::json!({ "format_24h": true, "show_seconds": false })
    );
    // User override applies on top of [bar] without clobbering bar.floating:
    assert_eq!(merged.bar.position, BarPosition::Bottom);
}

#[test]
fn load_layered_degrades_gracefully_on_malformed_or_invalid_user_layer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_path = dir.path().join("system/shell.toml");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

    fs::write(
        &sys_path,
        r#"
[bar]
floating = true

[idle]
lock_secs = 600
"#,
    )
    .expect("write sys shell.toml");

    // Case 1: syntactically broken TOML in user layer must preserve system defaults.
    fs::write(&user_path, "[[[broken toml").expect("write broken user");
    let after_syntax_err = ShellConfig::load_layered(&[sys_path.clone(), user_path.clone()])
        .expect("syntax error in user layer degrades gracefully");
    assert!(after_syntax_err.bar.floating);
    assert_eq!(after_syntax_err.idle.lock_secs, 600);

    // Case 2: schema-invalid value in user layer must also preserve system defaults.
    fs::write(&user_path, "[bar]\nposition = \"diagonal\"\n").expect("write schema-invalid user");
    let after_schema_err = ShellConfig::load_layered(&[sys_path, user_path])
        .expect("invalid field in user layer degrades gracefully");
    assert!(after_schema_err.bar.floating);
    assert_eq!(after_schema_err.idle.lock_secs, 600);
    assert_eq!(after_schema_err.bar.position, BarPosition::Top);
}

#[test]
fn shell_config_layers_for_env_and_save_atomic_protect_system_path() {
    let env = XdgEnv {
        home: Some(PathBuf::from("/home/alice")),
        xdg_data_dirs: Some("/opt/custom/share:/usr/share".to_owned()),
        exe_dir: Some(PathBuf::from("/usr/bin")),
        ..XdgEnv::default()
    };
    assert_eq!(
        shell_config_layers_for_env(&env),
        vec![
            PathBuf::from("/usr/share/kylver/shell.toml"),
            PathBuf::from("/opt/custom/share/kylver/shell.toml"),
            PathBuf::from("/home/alice/.local/share/kylver/shell.toml"),
            PathBuf::from("/home/alice/.config/kylver/shell.toml"),
        ]
    );

    let err = ShellConfig::default()
        .save_atomic(Path::new(SYSTEM_SHELL_CONFIG_PATH))
        .expect_err("save_atomic must refuse SYSTEM_SHELL_CONFIG_PATH");
    assert!(matches!(err, ServiceError::Config(_)));
}

#[test]
fn load_layered_with_errors_reports_malformed_and_invalid_layers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_path = dir.path().join("system/shell.toml");
    let user_path = dir.path().join("user/shell.toml");
    let missing_path = dir.path().join("user/missing.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

    fs::write(&sys_path, "[bar]\nfloating = true\n").expect("write sys");
    assert!(
        ShellConfig::inspect_user_file(&missing_path)
            .expect("missing")
            .is_none()
    );

    fs::write(&user_path, "[bar]\nfloating_margin_x = 31.0\n[broken\n").expect("write broken");
    let loaded = ShellConfig::load_layered_with_errors(&[sys_path.clone(), user_path.clone()])
        .expect("load_layered_with_errors");
    assert!(loaded.config.bar.floating);
    assert_eq!(loaded.errors.len(), 1);
    assert_eq!(loaded.errors[0].path, user_path);
    assert!(!loaded.errors[0].message.is_empty());
    assert!(ShellConfig::inspect_user_file(&user_path).is_err());

    fs::write(&user_path, "[idle]\ndim_secs = 90\n").expect("write alias user");
    let inspected = ShellConfig::inspect_user_file(&user_path)
        .expect("inspect alias")
        .expect("some");
    assert_eq!(inspected.idle.screensaver_secs, 90);
}

#[test]
fn load_layered_canonicalizes_idle_and_lock_alias_overrides() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_path = dir.path().join("system/shell.toml");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

    fs::write(
        &sys_path,
        r#"
[idle]
screensaver_secs = 150
dpms_secs = 300

[lock]
show_media_widget = true
lock_on_sleep = true
"#,
    )
    .expect("write sys shell.toml");

    fs::write(
        &user_path,
        r#"
[idle]
dim_secs = 75
dpms_off_secs = 180

[lock]
show_media = false
lock_before_suspend = false
"#,
    )
    .expect("write user shell.toml");

    let merged = ShellConfig::load_layered(&[sys_path, user_path])
        .expect("user alias layer cleanly overrides system canonical keys");
    assert_merged_dim_alias(&merged.idle);
    assert_merged_dpms_alias(&merged.idle);
    assert_merged_media_alias(&merged.lock);
    assert_merged_sleep_alias(&merged.lock);
}

#[test]
fn workspace_count_serde_roundtrip_default_clamping_and_layered_override() {
    // 1. Backwards-compatible default when omitted from shell.toml.
    let empty = ShellConfig::from_toml_str("").expect("parse empty shell.toml");
    assert_eq!(empty.workspace_count, DEFAULT_WORKSPACE_COUNT);
    assert_eq!(ShellConfig::default().workspace_count, 5);

    // 2. Range clamping on parse and normalize (0 -> 1, 99 -> 10).
    let low = ShellConfig::from_toml_str("workspace_count = 0\n").expect("parse low count");
    assert_eq!(low.workspace_count, MIN_WORKSPACE_COUNT);
    let high = ShellConfig::from_toml_str("workspace_count = 99\n").expect("parse high count");
    assert_eq!(high.workspace_count, MAX_WORKSPACE_COUNT);

    // 3. Pretty TOML round-trip + atomic persistence.
    let custom = ShellConfig {
        workspace_count: 8,
        ..ShellConfig::default()
    };
    let toml_text = custom
        .to_toml_string_pretty()
        .expect("serialize shell.toml with workspace_count");
    assert!(
        toml_text.contains("workspace_count = 8"),
        "expected top-level workspace_count = 8 in:\n{toml_text}"
    );
    let reparsed = ShellConfig::from_toml_str(&toml_text).expect("reparse workspace_count");
    assert_eq!(reparsed.workspace_count, 8);

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    custom.save_atomic(&path).expect("save atomic");
    let loaded = ShellConfig::load_from_path(&path).expect("load saved shell.toml");
    assert_eq!(loaded.workspace_count, 8);

    // 4. Layered merge: user shell.toml overrides system shell.toml.
    let sys_path = dir.path().join("system/shell.toml");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");
    fs::write(&sys_path, "workspace_count = 6\n").expect("write sys");
    fs::write(&user_path, "workspace_count = 10\n").expect("write user");
    let merged = ShellConfig::load_layered(&[sys_path, user_path]).expect("load layered");
    assert_eq!(merged.workspace_count, 10);
}

fn assert_retained_system_defaults(merged: &ShellConfig) {
    // System defaults survive when untouched by higher layers:
    assert!(merged.bar.floating);
    assert_eq!(merged.bar.background, BarBackgroundMode::Glassy);
    assert_eq!(merged.idle.lock_secs, 600);
}

fn assert_merged_dim_alias(idle: &IdleConfig) {
    assert_eq!(idle.screensaver_secs, 75);
    assert_eq!(idle.dim_secs(), 75);
}

fn assert_merged_dpms_alias(idle: &IdleConfig) {
    assert_eq!(idle.dpms_secs, 180);
    assert_eq!(idle.dpms_off_secs(), 180);
}

fn assert_merged_media_alias(lock: &LockConfig) {
    assert!(!lock.show_media_widget);
    assert!(!lock.show_media());
}

fn assert_merged_sleep_alias(lock: &LockConfig) {
    assert!(!lock.lock_on_sleep);
    assert!(!lock.lock_before_suspend());
}

#[test]
fn save_diff_atomic_layered_preserves_terminal_tombstone_and_ignores_blank_system_value() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_path = dir.path().join("sys/shell.toml");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::write(&sys_path, "[general]\nterminal = \"foot\"\n").expect("write sys");

    let sys_cfg = ShellConfig::load_from_path(&sys_path).expect("load sys");
    let mut cleared = sys_cfg.clone();
    cleared.general.terminal = None;
    ShellConfig::save_diff_atomic_layered(&user_path, &sys_cfg, &cleared, Some(&sys_cfg))
        .expect("clear terminal");
    let after_clear = fs::read_to_string(&user_path).expect("read after clear");
    assert!(after_clear.contains("terminal = \"\""), "{after_clear}");
    assert_eq!(
        ShellConfig::load_layered(&[sys_path.clone(), user_path.clone()])
            .expect("merged after clear")
            .general
            .terminal,
        None
    );

    // No-op save does not rewrite the file.
    let mtime_before = fs::metadata(&user_path)
        .expect("stat")
        .modified()
        .expect("mtime");
    ShellConfig::save_diff_atomic_layered(&user_path, &cleared, &cleared, Some(&sys_cfg))
        .expect("no-op save");
    assert_eq!(
        fs::metadata(&user_path)
            .expect("stat after")
            .modified()
            .expect("mtime after"),
        mtime_before
    );

    // Unrelated edit preserves the terminal = "" tombstone.
    let mut unrelated = cleared.clone();
    unrelated.bar.floating = true;
    ShellConfig::save_diff_atomic_layered(&user_path, &cleared, &unrelated, Some(&sys_cfg))
        .expect("unrelated save");
    let after_unrelated = fs::read_to_string(&user_path).expect("read after unrelated");
    assert!(
        after_unrelated.contains("terminal = \"\""),
        "{after_unrelated}"
    );
    assert!(
        ShellConfig::load_layered(&[sys_path, user_path])
            .expect("merged after unrelated")
            .bar
            .floating
    );

    // Unnormalized whitespace in system_base must not emit spurious tombstones.
    let clean_user = dir.path().join("clean-user/shell.toml");
    let mut blank_sys = ShellConfig::default();
    blank_sys.general.terminal = Some("   ".to_owned());
    let mut edited = ShellConfig::default();
    edited.bar.floating = true;
    ShellConfig::save_diff_atomic_layered(
        &clean_user,
        &ShellConfig::default(),
        &edited,
        Some(&blank_sys),
    )
    .expect("save with whitespace system_base");
    let clean_raw = fs::read_to_string(&clean_user).expect("read clean user");
    assert!(
        !clean_raw.contains("terminal"),
        "whitespace system_base must not emit tombstone: {clean_raw}"
    );
}

#[test]
fn load_layered_canonicalizes_bar_layout_and_notification_aliases_across_layers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_path = dir.path().join("system/shell.toml");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

    fs::write(
        &sys_path,
        r#"
[bar.layout]
center-begin = ["kylver.clock"]

[notifications]
max_visible = 3
muted_apps = ["OldApp"]

[[notifications.rules]]
app_name = "OldApp"
bypass_dnd = false
"#,
    )
    .expect("write sys");

    fs::write(
        &user_path,
        r#"
[bar.layout]
center_begin = ["kylver.perf"]

[notifications]
maxVisible = 6
mutedApps = ["Slack", "Discord"]

[[notifications.rules]]
appName = "Pager"
bypassDnd = true
"#,
    )
    .expect("write user");

    let loaded =
        ShellConfig::load_layered_with_errors(&[sys_path, user_path]).expect("load layered");
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);
    assert_eq!(
        loaded
            .config
            .bar
            .layout
            .as_ref()
            .map(|l| l.center_begin.as_slice()),
        Some(&["kylver.perf".to_owned()][..])
    );
    assert_eq!(loaded.config.notifications.max_visible, 6);
    assert_eq!(
        loaded.config.notifications.muted_apps,
        vec!["Slack".to_owned(), "Discord".to_owned()]
    );
    assert_eq!(loaded.config.notifications.rules.len(), 1);
    assert_eq!(
        loaded.config.notifications.rules[0].app_name.as_deref(),
        Some("Pager")
    );
    assert!(loaded.config.notifications.rules[0].bypass_dnd);
}

#[test]
fn load_layered_salvages_valid_user_fields_when_another_field_is_invalid() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_path = dir.path().join("system/shell.toml");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

    fs::write(&sys_path, "[bar]\nposition = \"top\"\n").expect("write sys");
    fs::write(
        &user_path,
        r#"
future_unknown_key = true

[bar]
position = "diagonal"
floating = true

[launcher]
backdrop_dim = 60

[notifications]
muted_apps = ["Slack", "Discord"]
"#,
    )
    .expect("write user");

    let loaded =
        ShellConfig::load_layered_with_errors(&[sys_path, user_path]).expect("load layered");
    assert_eq!(loaded.errors.len(), 1);
    assert_eq!(loaded.config.bar.position, BarPosition::Top);
    assert!(loaded.config.bar.floating);
    assert_eq!(loaded.config.launcher.backdrop_dim, 60);
    assert_eq!(
        loaded.config.notifications.muted_apps,
        vec!["Slack".to_owned(), "Discord".to_owned()]
    );
}

#[test]
fn load_layered_prefers_canonical_over_redundant_alias_in_same_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");
    fs::write(
        &user_path,
        r#"
[bar.layout]
center-begin = ["kylver.old"]
center_begin = ["kylver.new"]

[idle]
dim_secs = 11
screensaver_secs = 222
dpms_off_secs = 33
dpms_secs = 444

[lock]
lock_before_suspend = false
lock_on_sleep = true
show_media = false
show_media_widget = true

[notifications]
muted_apps = ["Old"]
mutedApps = ["Slack"]
"#,
    )
    .expect("write duplicate-alias shell.toml");

    let loaded = ShellConfig::load_layered_with_errors(&[user_path]).expect("load layered");
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);
    let cfg = &loaded.config;
    assert_eq!(
        (
            cfg.bar.layout.as_ref().map(|l| l.center_begin.as_slice()),
            cfg.idle.screensaver_secs,
            cfg.idle.dpms_secs,
            cfg.lock.lock_on_sleep,
            cfg.lock.show_media_widget,
            cfg.notifications.muted_apps.as_slice(),
        ),
        (
            Some(&["kylver.new".to_owned()][..]),
            222,
            444,
            true,
            true,
            &["Slack".to_owned()][..],
        )
    );
}

#[test]
fn update_muted_apps_atomic_preserves_existing_keys_and_overrides_system_layer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");
    fs::write(
        &user_path,
        "# keep me\n[notifications]\nmuted_apps = [\"OldApp\"]\n",
    )
    .expect("seed user shell.toml");

    ShellConfig::update_muted_apps_atomic(&user_path, "Slack", true, &[]).expect("add Slack");
    ShellConfig::update_muted_apps_atomic(&user_path, "Discord", true, &[]).expect("add Discord");
    let raw = fs::read_to_string(&user_path).expect("read");
    assert!(raw.contains("# keep me"), "{raw}");
    assert!(raw.contains("muted_apps"), "preserve existing key:\n{raw}");
    let cfg = ShellConfig::load_from_path(&user_path).expect("parse");
    assert_eq!(
        cfg.notifications.muted_apps,
        vec!["OldApp", "Slack", "Discord"]
    );

    let fresh_user = dir.path().join("fresh/shell.toml");
    let system_base = vec!["SysApp".to_owned()];
    ShellConfig::update_muted_apps_atomic(&fresh_user, "SysApp", false, &system_base)
        .expect("unmute system default");
    let override_cfg = ShellConfig::load_from_path(&fresh_user).expect("parse fresh");
    assert!(override_cfg.notifications.muted_apps.is_empty());
}

#[test]
fn hidden_apps_defaults_normalizes_and_updates_atomically() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");
    fs::write(
        &user_path,
        "# keep launcher comment\n[launcher]\nmax_recent = 6\n",
    )
    .expect("seed user shell.toml");

    let legacy = ShellConfig::load_from_path(&user_path).expect("parse legacy");
    assert!(legacy.launcher.hidden_apps.is_empty());

    ShellConfig::update_hidden_apps_atomic(&user_path, "foot", true, &[]).expect("hide foot");
    ShellConfig::update_hidden_apps_atomic(&user_path, "btop", true, &[]).expect("hide btop");
    ShellConfig::update_hidden_apps_atomic(&user_path, "foot", true, &[]).expect("dedup foot");

    let raw = fs::read_to_string(&user_path).expect("read updated");
    assert!(raw.contains("# keep launcher comment"), "{raw}");
    let hidden = ShellConfig::load_from_path(&user_path).expect("parse hidden");
    assert_eq!(hidden.launcher.hidden_apps, vec!["foot", "btop"]);
    assert!(hidden.launcher.is_app_hidden("foot"));
    assert!(!hidden.launcher.is_app_hidden("firefox"));

    ShellConfig::update_hidden_apps_atomic(&user_path, "foot", false, &[]).expect("restore foot");
    let restored = ShellConfig::load_from_path(&user_path).expect("parse restored");
    assert_eq!(restored.launcher.hidden_apps, vec!["btop"]);

    let normalized = crate::LauncherConfig {
        hidden_apps: vec![
            "  alpha ".to_owned(),
            String::new(),
            "alpha".to_owned(),
            "beta".to_owned(),
        ],
        ..crate::LauncherConfig::default()
    }
    .normalized();
    assert_eq!(normalized.hidden_apps, vec!["alpha", "beta"]);
}
