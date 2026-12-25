// SPDX-License-Identifier: MIT

use std::fs;

use kylver_luau::KeybindOverrides;
use kylver_services::{ServicePaths, ShellConfig, SyncConfig};
use kylver_tokens::{InputConfig, ThemeTone};

use crate::host::{
    ConfigFileKind, ConfigFileStatus, KylverSettingsHost, LiveSettingsHost, ResetSelection,
};

fn make_live_host(root: &std::path::Path) -> (LiveSettingsHost, ServicePaths, std::path::PathBuf) {
    let paths = ServicePaths::in_dir(root);
    let keybinds_path = root.join("config/keybinds.toml");
    fs::create_dir_all(root.join("config")).expect("mkdir config");
    let host = LiveSettingsHost::with_service_paths(
        paths.clone(),
        Some(keybinds_path.clone()),
        root.join("missing.sock"),
        None,
    );
    (host, paths, keybinds_path)
}

#[test]
fn malformed_shell_toml_blocks_writes_keeps_last_good_and_preserves_after_repair() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (host, paths, _) = make_live_host(tmp.path());
    let shell_path = paths.shell_config.expect("shell_config path");

    let valid = "[bar]\nfloating = false\nfloating_margin_x = 31.0\n";
    fs::write(&shell_path, valid).expect("write valid shell.toml");
    assert!((host.shell_config().bar.floating_margin_x - 31.0).abs() < f32::EPSILON);
    assert_eq!(host.config_health().shell, ConfigFileStatus::Ok);

    let broken = "[bar]\nfloating = false\nfloating_margin_x = 31.0\n[unfinished\n";
    fs::write(&shell_path, broken).expect("write malformed shell.toml");
    let last_good = host.shell_config();
    assert!((last_good.bar.floating_margin_x - 31.0).abs() < f32::EPSILON);
    assert!(host.config_health().shell.is_error());

    let mut attempt = last_good;
    attempt.bar.floating = true;
    let err = host
        .save_shell_config(&attempt)
        .expect_err("malformed shell.toml must refuse save");
    assert!(err.contains(&shell_path.display().to_string()), "{err}");
    assert!(err.contains("shell.toml"), "{err}");
    assert_eq!(fs::read_to_string(&shell_path).expect("read"), broken);

    let variant_err = host
        .save_theme_variant("nord", ThemeTone::Contrast)
        .expect_err("malformed shell.toml must refuse theme variant save");
    assert!(variant_err.contains(&shell_path.display().to_string()));
    assert_eq!(fs::read_to_string(&shell_path).expect("read"), broken);

    fs::write(&shell_path, valid).expect("repair shell.toml");
    let mut repaired = host.shell_config();
    assert_eq!(host.config_health().shell, ConfigFileStatus::Ok);
    repaired.bar.floating = true;
    host.save_shell_config(&repaired)
        .expect("save after repair");
    let saved = ShellConfig::load_from_path(&shell_path).expect("reload repaired");
    assert!(saved.bar.floating);
    assert!((saved.bar.floating_margin_x - 31.0).abs() < f32::EPSILON);
}

#[test]
fn cold_save_shell_config_keeps_system_layer_values_inherited() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sys_dir = tmp.path().join("system");
    let cfg_dir = tmp.path().join("config");
    fs::create_dir_all(&sys_dir).expect("mkdir system");
    fs::create_dir_all(&cfg_dir).expect("mkdir config");

    let sys_shell = sys_dir.join("shell.toml");
    let user_shell = cfg_dir.join("shell.toml");
    fs::write(
        &sys_shell,
        "[bar]\nfloating = true\n\n[idle]\nlock_secs = 600\n",
    )
    .expect("write system shell.toml");
    fs::write(&user_shell, "[launcher]\nbackdrop_dim = 36\n").expect("write user shell.toml");

    let (host, paths, _) = make_live_host(tmp.path());
    let mut edited = ShellConfig::load_layered(&paths.shell_config_layers()).expect("load layered");
    assert!(edited.bar.floating);
    assert_eq!(edited.idle.lock_secs, 600);
    edited.launcher.backdrop_dim = 45;

    // Invoke save_shell_config before host.shell_config() populates last_good_shell_config().
    host.save_shell_config(&edited)
        .expect("cold save_shell_config");

    let user_written = fs::read_to_string(&user_shell).expect("read user shell.toml");
    assert!(user_written.contains("backdrop_dim = 45"), "{user_written}");
    for omitted in ["floating", "lock_secs", "[bar]", "[idle]"] {
        assert!(
            !user_written.contains(omitted),
            "unexpected `{omitted}`:\n{user_written}"
        );
    }
}

#[test]
fn malformed_keybinds_toml_blocks_writes_keeps_last_good_and_preserves_after_repair() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (host, _, kb_path) = make_live_host(tmp.path());

    let valid = "resize_step_px = 32\n[bindings]\nwindow_close = \"Mod+X\"\n";
    fs::write(&kb_path, valid).expect("write valid keybinds.toml");
    assert!(
        host.keybinds()
            .iter()
            .any(|k| k.id == "window_close" && k.current_chord == "Mod+X")
    );
    assert_eq!(host.config_health().keybinds, ConfigFileStatus::Ok);

    let broken = "resize_step_px = 32\n[bindings]\nwindow_close = \"Mod+X\"\n[unfinished\n";
    fs::write(&kb_path, broken).expect("write malformed keybinds.toml");
    assert!(
        host.keybinds()
            .iter()
            .any(|k| k.id == "window_close" && k.current_chord == "Mod+X")
    );
    assert!(host.config_health().keybinds.is_error());

    let err = host
        .set_resize_step_px(64)
        .expect_err("malformed keybinds.toml must refuse resize step edit");
    assert!(err.contains(&kb_path.display().to_string()), "{err}");
    assert!(err.contains("keybinds.toml"), "{err}");
    assert_files_match(&[(&kb_path, broken)]);

    assert!(host.reset_all_keybinds().is_err());
    assert_files_match(&[(&kb_path, broken)]);

    fs::write(&kb_path, valid).expect("repair keybinds.toml");
    host.set_resize_step_px(64).expect("save after repair");
    let reloaded = KeybindOverrides::load_from_path(&kb_path).expect("reload repaired");
    assert_eq!(reloaded.resize_step_px, Some(64));
    assert_eq!(
        reloaded.bindings.get("window_close").map(String::as_str),
        Some("Mod+X")
    );
}

#[test]
fn malformed_input_toml_blocks_writes_keeps_last_good_and_preserves_after_repair() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (host, _, _) = make_live_host(tmp.path());
    let input_path = tmp.path().join("config/input.toml");

    let valid = "[keyboard]\nlayout = \"us,de\"\nrepeat_delay = 300\n";
    fs::write(&input_path, valid).expect("write valid input.toml");
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,de");
    assert_eq!(host.config_health().input, ConfigFileStatus::Ok);

    let broken = "[keyboard]\nlayout = \"us,de\"\nrepeat_delay = 300\n[unfinished\n";
    fs::write(&input_path, broken).expect("write malformed input.toml");
    let last_good = host.load_input_config().config;
    assert_eq!(last_good.keyboard.layout, "us,de");
    assert!(host.config_health().input.is_error());

    let mut attempt = last_good;
    attempt.keyboard.repeat_delay = 220;
    let err = host
        .save_input_config(&attempt)
        .expect_err("malformed input.toml must refuse save");
    assert!(err.contains(&input_path.display().to_string()), "{err}");
    assert!(err.contains("input.toml"), "{err}");
    assert_eq!(fs::read_to_string(&input_path).expect("read"), broken);

    fs::write(&input_path, valid).expect("repair input.toml");
    let mut repaired = host.load_input_config().config;
    assert_eq!(host.config_health().input, ConfigFileStatus::Ok);
    repaired.keyboard.repeat_delay = 220;
    host.save_input_config(&repaired)
        .expect("save after repair");
    let reloaded = InputConfig::from_toml_file(&input_path).expect("reload repaired");
    assert_eq!(reloaded.keyboard.layout, "us,de");
    assert_eq!(reloaded.keyboard.repeat_delay, 220);
}

#[test]
fn malformed_sync_toml_blocks_writes_and_preserves_after_repair() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (host, paths, _) = make_live_host(tmp.path());
    let sync_path = paths.sync_config.expect("sync_config path");
    fs::create_dir_all(sync_path.parent().expect("sync parent")).expect("mkdir sync parent");

    let valid = "tone = \"contrast\"\ndebounce_ms = 250\n";
    let broken = "tone = \"contrast\"\ndebounce_ms = 250\n[unfinished\n";
    fs::write(&sync_path, broken).expect("write malformed sync.toml");

    let _ = host.sync_status();
    assert!(host.config_health().sync.is_error());

    let err = host
        .sync_set_enabled(false)
        .expect_err("malformed sync.toml must refuse write");
    assert!(err.contains(&sync_path.display().to_string()), "{err}");
    assert!(err.contains("sync.toml"), "{err}");
    assert_eq!(fs::read_to_string(&sync_path).expect("read"), broken);

    fs::write(&sync_path, valid).expect("repair sync.toml");
    host.sync_set_enabled(false).expect("save after repair");
    let reloaded = SyncConfig::load_from_path(&sync_path).expect("reload repaired");
    assert!(!reloaded.enabled);
    assert_eq!(reloaded.tone, ThemeTone::Contrast);
    assert_eq!(reloaded.debounce_ms, 250);
}

#[test]
fn cold_start_malformed_sync_toml_pauses_status_surfaces_error_and_restores_opt_out() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let sync_path = paths.sync_config.clone().expect("sync_config path");
    fs::create_dir_all(sync_path.parent().expect("sync parent")).expect("mkdir sync parent");
    fs::write(
        &sync_path,
        "enabled = false\nauto_sync_on_change = false\n[unfinished\n",
    )
    .expect("write malformed sync.toml");

    let host = LiveSettingsHost::with_service_paths(
        paths,
        Some(tmp.path().join("config/keybinds.toml")),
        tmp.path().join("missing.sock"),
        None,
    );
    let status = host.sync_status();
    assert!(!status.enabled);
    assert!(!status.auto_sync_on_change);
    let health = host.config_health();
    let (err_path, err_msg) = health
        .error_for(ConfigFileKind::Sync)
        .expect("sync error surfaced");
    assert_eq!(err_path, sync_path.as_path());
    assert!(!err_msg.is_empty());

    fs::write(&sync_path, "enabled = false\nauto_sync_on_change = false\n")
        .expect("repair sync.toml");
    let repaired = host.sync_status();
    assert!(!repaired.enabled);
    assert!(!repaired.auto_sync_on_change);
    assert_eq!(host.config_health().sync, ConfigFileStatus::Ok);
}

#[test]
fn hot_reload_malformed_sync_toml_retains_last_good_status_and_surfaces_error() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (host, paths, _) = make_live_host(tmp.path());
    let sync_path = paths.sync_config.expect("sync_config path");
    fs::create_dir_all(sync_path.parent().expect("sync parent")).expect("mkdir sync parent");
    fs::write(
        &sync_path,
        "enabled = true\nauto_sync_on_change = false\ntone = \"contrast\"\n",
    )
    .expect("write valid sync.toml");

    let initial = host.sync_status();
    assert!(initial.enabled);
    assert!(!initial.auto_sync_on_change);
    assert_eq!(initial.global_tone, ThemeTone::Contrast);
    assert_eq!(host.config_health().sync, ConfigFileStatus::Ok);

    fs::write(
        &sync_path,
        "enabled = false\nauto_sync_on_change = true\n[unfinished\n",
    )
    .expect("corrupt sync.toml");
    let while_broken = host.sync_status();
    assert!(while_broken.enabled);
    assert!(!while_broken.auto_sync_on_change);
    assert_eq!(while_broken.global_tone, ThemeTone::Contrast);
    let health = host.config_health();
    let (err_path, _) = health
        .error_for(ConfigFileKind::Sync)
        .expect("sync error surfaced");
    assert_eq!(err_path, sync_path.as_path());
}

#[test]
fn backup_and_reset_config_saves_timestamped_backup_before_resetting() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (host, paths, _) = make_live_host(tmp.path());
    let shell_path = paths.shell_config.expect("shell_config path");
    let broken = "[bar]\nfloating_margin_x = 31.0\n[unfinished\n";
    fs::write(&shell_path, broken).expect("write broken shell.toml");

    let msg = host
        .backup_and_reset_config(ConfigFileKind::Shell)
        .expect("backup and reset");
    assert!(msg.contains("shell.toml.bak-"), "{msg}");
    assert_eq!(host.config_health().shell, ConfigFileStatus::Ok);

    let backups: Vec<_> = fs::read_dir(tmp.path().join("config"))
        .expect("read_dir")
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("shell.toml.bak-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(
        fs::read_to_string(backups[0].path()).expect("read backup"),
        broken
    );
    let reset = ShellConfig::load_from_path(&shell_path).expect("load reset shell.toml");
    assert_eq!(reset, ShellConfig::default());
}

fn assert_files_match(entries: &[(&std::path::Path, &str)]) {
    for &(path, expected) in entries {
        assert_eq!(
            fs::read_to_string(path).expect("read"),
            expected,
            "unexpected contents in {}",
            path.display()
        );
    }
}

#[test]
fn backup_and_reset_refuses_to_reset_healthy_user_shell_for_malformed_system_layer() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sys_dir = tmp.path().join("system");
    let cfg_dir = tmp.path().join("config");
    fs::create_dir_all(&sys_dir).expect("mkdir system");
    fs::create_dir_all(&cfg_dir).expect("mkdir config");

    let sys_shell = sys_dir.join("shell.toml");
    let user_shell = cfg_dir.join("shell.toml");
    let sys_broken = "[bar]\nfloating = true\n[unfinished\n";
    let user_valid = "[bar]\nfloating = false\nfloating_margin_x = 31.0\n";
    fs::write(&sys_shell, sys_broken).expect("write malformed system shell.toml");
    fs::write(&user_shell, user_valid).expect("write valid user shell.toml");

    let mut paths = ServicePaths::in_dir(tmp.path());
    paths.system_shell_configs = vec![sys_shell.clone()];
    let host = LiveSettingsHost::with_service_paths(
        paths,
        Some(cfg_dir.join("keybinds.toml")),
        tmp.path().join("missing.sock"),
        None,
    );

    let _ = host.shell_config();
    let reported_path = host
        .config_health()
        .error_for(ConfigFileKind::Shell)
        .map(|(p, _)| p.to_path_buf());
    assert_eq!(reported_path.as_deref(), Some(sys_shell.as_path()));

    let err = host
        .backup_and_reset_config(ConfigFileKind::Shell)
        .expect_err("must refuse resetting user shell.toml when system layer is malformed");
    assert!(err.contains(&user_shell.display().to_string()), "{err}");
    assert!(err.contains(&sys_shell.display().to_string()), "{err}");
    assert_files_match(&[(&user_shell, user_valid), (&sys_shell, sys_broken)]);

    let backups: Vec<_> = fs::read_dir(&cfg_dir)
        .expect("read_dir")
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("shell.toml.bak-")
        })
        .collect();
    assert!(
        backups.is_empty(),
        "must not create backup of healthy user file"
    );
    let after_path = host
        .config_health()
        .error_for(ConfigFileKind::Shell)
        .map(|(p, _)| p.to_path_buf());
    assert_eq!(after_path.as_deref(), Some(sys_shell.as_path()));
}

#[test]
fn guard_config_write_preserves_malformed_system_shell_layer_across_failing_reset() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sys_dir = tmp.path().join("system");
    let cfg_dir = tmp.path().join("config");
    fs::create_dir_all(&sys_dir).expect("mkdir system");
    fs::create_dir_all(&cfg_dir).expect("mkdir config");

    let sys_shell = sys_dir.join("shell.toml");
    let user_shell = cfg_dir.join("shell.toml");
    let kb_path = cfg_dir.join("keybinds.toml");
    let sys_broken = "[bar]\nfloating = true\n[unfinished\n";
    let user_valid = "[bar]\nfloating = false\nfloating_margin_x = 31.0\n";
    let kb_broken = "resize_step_px = 32\n[unfinished\n";
    fs::write(&sys_shell, sys_broken).expect("write malformed system shell.toml");
    fs::write(&user_shell, user_valid).expect("write valid user shell.toml");
    fs::write(&kb_path, kb_broken).expect("write malformed keybinds.toml");

    let mut paths = ServicePaths::in_dir(tmp.path());
    paths.system_shell_configs = vec![sys_shell.clone()];
    let host = LiveSettingsHost::with_service_paths(
        paths,
        Some(kb_path.clone()),
        tmp.path().join("missing.sock"),
        None,
    );

    let _ = host.shell_config();
    assert_eq!(
        host.config_health()
            .error_for(ConfigFileKind::Shell)
            .map(|(p, _)| p.to_path_buf()),
        Some(sys_shell.clone())
    );

    host.guard_config_write(ConfigFileKind::Shell)
        .expect("healthy user shell.toml passes write guard");
    assert_eq!(
        host.config_health()
            .error_for(ConfigFileKind::Shell)
            .map(|(p, _)| p.to_path_buf()),
        Some(sys_shell.clone())
    );

    let err = host
        .reset_defaults(None)
        .expect_err("malformed keybinds.toml must block reset_defaults(None)");
    assert!(err.contains("keybinds.toml"), "{err}");
    assert_eq!(
        host.config_health()
            .error_for(ConfigFileKind::Shell)
            .map(|(p, _)| p.to_path_buf()),
        Some(sys_shell)
    );
    assert_files_match(&[(&user_shell, user_valid), (&kb_path, kb_broken)]);
}

#[test]
fn reset_defaults_all_guards_shell_and_keybinds_before_mutating_files() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (host, paths, kb_path) = make_live_host(tmp.path());
    let shell_path = paths.shell_config.expect("shell_config path");
    let theme_path = paths.user_theme.expect("user_theme path");

    let theme_valid = "[palette]\naccent = \"#112233\"\n";
    let shell_valid = "[bar]\nfloating = false\nfloating_margin_x = 31.0\n";
    let kb_broken = "resize_step_px = 32\n[unfinished\n";
    fs::write(&theme_path, theme_valid).expect("write theme.toml");
    fs::write(&shell_path, shell_valid).expect("write shell.toml");
    fs::write(&kb_path, kb_broken).expect("write malformed keybinds.toml");

    let err = host
        .reset_defaults(None)
        .expect_err("malformed keybinds.toml must block reset_defaults(None)");
    assert!(err.contains("keybinds.toml"), "{err}");
    assert_files_match(&[
        (&theme_path, theme_valid),
        (&shell_path, shell_valid),
        (&kb_path, kb_broken),
    ]);

    let shell_broken = "[bar]\nfloating_margin_x = 31.0\n[unfinished\n";
    let kb_valid = "resize_step_px = 32\n[bindings]\nwindow_close = \"Mod+X\"\n";
    fs::write(&shell_path, shell_broken).expect("write malformed shell.toml");
    fs::write(&kb_path, kb_valid).expect("write keybinds.toml");

    let err = host
        .reset_defaults(None)
        .expect_err("malformed shell.toml must block reset_defaults(None)");
    assert!(err.contains("shell.toml"), "{err}");
    assert_files_match(&[
        (&theme_path, theme_valid),
        (&shell_path, shell_broken),
        (&kb_path, kb_valid),
    ]);
}

struct ResetFixtures {
    host: LiveSettingsHost,
    theme_path: std::path::PathBuf,
    shell_path: std::path::PathBuf,
    kb_path: std::path::PathBuf,
    layouts_path: std::path::PathBuf,
}

fn seed_reset_fixtures(
    root: &std::path::Path,
    layouts_path: std::path::PathBuf,
    theme_raw: &str,
) -> ResetFixtures {
    let (mut host, paths, kb_path) = make_live_host(root);
    let shell_path = paths.shell_config.expect("shell_config path");
    let theme_path = paths.user_theme.expect("user_theme path");
    host.set_layouts_config_path(layouts_path.clone());
    fs::write(&theme_path, theme_raw).expect("write theme.toml");
    fs::write(
        &shell_path,
        "[bar]\nfloating = false\nfloating_margin_x = 31.0\n",
    )
    .expect("write shell.toml");
    fs::write(
        &kb_path,
        "resize_step_px = 32\n[bindings]\nwindow_close = \"Mod+X\"\n",
    )
    .expect("write keybinds.toml");
    if let Some(parent) = layouts_path.parent() {
        fs::create_dir_all(parent).expect("mkdir layouts parent");
    }
    fs::write(&layouts_path, "[workspaces]\n1 = \"kylver.scroll\"\n").expect("write layouts.toml");
    ResetFixtures {
        host,
        theme_path,
        shell_path,
        kb_path,
        layouts_path,
    }
}

fn single_backup_dir(root: &std::path::Path) -> std::path::PathBuf {
    let backups: Vec<_> = fs::read_dir(root.join("config/backups"))
        .expect("read backups dir")
        .map(|e| e.expect("entry").path())
        .collect();
    assert_eq!(backups.len(), 1);
    backups[0].clone()
}

#[test]
fn reset_selected_defaults_backs_up_selected_files_and_preserves_unselected() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let theme_raw = "preset = \"nord\"\n[palette]\naccent = \"#112233\"\n";
    let shell_raw = "[bar]\nfloating = false\nfloating_margin_x = 31.0\n";
    let kb_raw = "resize_step_px = 32\n[bindings]\nwindow_close = \"Mod+X\"\n";
    let layouts_raw = "[workspaces]\n1 = \"kylver.scroll\"\n";
    let fx = seed_reset_fixtures(
        tmp.path(),
        tmp.path().join("config/layouts.toml"),
        theme_raw,
    );

    let backup_dir = fx
        .host
        .reset_selected_defaults(ResetSelection::default())
        .expect("default selective reset")
        .expect("backup dir created");
    assert_files_match(&[
        (&backup_dir.join("theme.toml"), theme_raw),
        (&backup_dir.join("shell.toml"), shell_raw),
        (&backup_dir.join("keybinds.toml"), kb_raw),
        (&fx.layouts_path, layouts_raw),
    ]);
    assert!(!backup_dir.join("layouts.toml").exists());
    assert!(
        !fs::read_to_string(&fx.theme_path)
            .expect("reset theme")
            .contains("#112233")
    );
    assert!(
        !fs::read_to_string(&fx.kb_path)
            .expect("reset keybinds")
            .contains("Mod+X")
    );

    let layouts_backup = fx
        .host
        .reset_selected_defaults(ResetSelection {
            theme_overrides: false,
            shell: false,
            keybinds: false,
            layouts: true,
        })
        .expect("reset layouts only")
        .expect("layouts backup dir");
    assert_files_match(&[(&layouts_backup.join("layouts.toml"), layouts_raw)]);
    assert!(!layouts_backup.join("shell.toml").exists());
    assert!(
        fs::read_to_string(&fx.layouts_path)
            .expect("reset layouts")
            .trim()
            .is_empty()
    );
}

#[test]
fn reset_selected_defaults_reports_backup_dir_when_write_fails() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let theme_broken = "[palette\naccent = \"#112233\"\n";
    let shell_raw = "[bar]\nfloating = false\nfloating_margin_x = 31.0\n";
    let kb_raw = "resize_step_px = 32\n[bindings]\nwindow_close = \"Mod+X\"\n";
    let layouts_raw = "[workspaces]\n1 = \"kylver.scroll\"\n";
    let fx = seed_reset_fixtures(
        tmp.path(),
        tmp.path().join("config/layouts.toml"),
        theme_broken,
    );

    let err = fx
        .host
        .reset_selected_defaults(ResetSelection {
            theme_overrides: true,
            shell: true,
            keybinds: true,
            layouts: true,
        })
        .expect_err("malformed theme.toml must fail reset");
    let backup_dir = single_backup_dir(tmp.path());
    assert!(err.contains(&backup_dir.display().to_string()), "{err}");
    assert_files_match(&[
        (&fx.theme_path, theme_broken),
        (&fx.shell_path, shell_raw),
        (&fx.kb_path, kb_raw),
        (&fx.layouts_path, layouts_raw),
        (&backup_dir.join("theme.toml"), theme_broken),
        (&backup_dir.join("shell.toml"), shell_raw),
        (&backup_dir.join("keybinds.toml"), kb_raw),
        (&backup_dir.join("layouts.toml"), layouts_raw),
    ]);
}

#[cfg(unix)]
#[test]
fn reset_selected_defaults_reports_backup_dir_on_mid_way_layouts_write_failure() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let ro_dir = tmp.path().join("ro-layouts");
    let fx = seed_reset_fixtures(
        tmp.path(),
        ro_dir.join("layouts.toml"),
        "preset = \"nord\"\n[palette]\naccent = \"#112233\"\n",
    );

    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).expect("chmod 0555");
    let result = fx.host.reset_selected_defaults(ResetSelection {
        theme_overrides: true,
        shell: true,
        keybinds: true,
        layouts: true,
    });
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).expect("restore perms");

    // Skip assertion when running as root (CAP_DAC_OVERRIDE bypasses 0555).
    if let Err(err) = result {
        assert!(err.contains("layouts.toml"), "{err}");
        let backup_dir = single_backup_dir(tmp.path());
        assert!(err.contains(&backup_dir.display().to_string()), "{err}");
        assert_files_match(&[
            (
                &backup_dir.join("shell.toml"),
                "[bar]\nfloating = false\nfloating_margin_x = 31.0\n",
            ),
            (
                &backup_dir.join("keybinds.toml"),
                "resize_step_px = 32\n[bindings]\nwindow_close = \"Mod+X\"\n",
            ),
            (
                &backup_dir.join("layouts.toml"),
                "[workspaces]\n1 = \"kylver.scroll\"\n",
            ),
        ]);
    }
}
