// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn tone_global_and_per_target_overrides_produce_distinct_outputs() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);

    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let theme_file = kitty_dir.join("kylver-theme.conf");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    // Default tone
    svc.run(None, false, &inputs).expect("default sync");
    let default_content = fs::read_to_string(&theme_file).expect("read default");
    assert!(default_content.contains("# tone=default"));

    // Global darker tone
    svc.set_default_tone(ThemeTone::Darker);
    svc.run(None, false, &inputs).expect("darker sync");
    let darker_content = fs::read_to_string(&theme_file).expect("read darker");
    assert!(darker_content.contains("# tone=darker"));
    assert_ne!(default_content, darker_content);

    // Global lighter tone
    svc.set_default_tone(ThemeTone::Lighter);
    svc.run(None, false, &inputs).expect("lighter sync");
    let lighter_content = fs::read_to_string(&theme_file).expect("read lighter");
    assert!(lighter_content.contains("# tone=lighter"));
    assert_ne!(darker_content, lighter_content);

    // Per-target contrast override beats global lighter
    svc.set_target_tone("kylver.kitty", SyncToneOverride::Contrast)
        .expect("set target contrast");
    svc.run(None, false, &inputs).expect("contrast sync");
    let contrast_content = fs::read_to_string(&theme_file).expect("read contrast");
    assert!(contrast_content.contains("# tone=contrast"));
    assert_ne!(lighter_content, contrast_content);

    // Verify legacy global tone field is ignored and per-target override persists cleanly
    let persisted = SyncConfig::load_from_path(&fx.config_path).expect("load sync.toml");
    assert_eq!(
        persisted.targets.get("kylver.kitty").and_then(|t| t.tone),
        Some(ThemeTone::Contrast)
    );
    let legacy = SyncConfig::from_toml_str("enabled = true\ntone = \"darker\"\n")
        .expect("legacy sync.toml with global tone must load cleanly");
    assert!(legacy.enabled);
    let saved_toml = legacy.to_toml_string_pretty().expect("serialize sync.toml");
    assert!(!saved_toml.contains("tone ="));
}

#[test]
fn changing_plugin_setting_updates_ctx_settings_and_resyncs_only_affected_target() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    fx.write_plugin(&EDITORS);

    let cfg = fx.xdg.config_home().expect("cfg");
    fs::create_dir_all(cfg.join("kitty")).expect("mkdir kitty");
    fs::create_dir_all(cfg.join("zed")).expect("mkdir zed");
    fs::write(cfg.join("zed/settings.json"), "{}\n").expect("write zed");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default()
            .with_binary("kitty")
            .with_binary("zed"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    svc.run(None, false, &inputs).expect("initial sync");
    assert_eq!(reloader.recorded_signals().len(), 1);
    assert_eq!(reloader.recorded_gsettings_writes().len(), 1);

    // Update a RuneShell-style setting on kitty only via IPC command
    let val = svc
        .handle_ipc_command(
            &SyncCommand::SetSetting {
                target: "kylver.kitty".to_owned(),
                key: "palette_style".to_owned(),
                value: serde_json::Value::String("muted".to_owned()),
            },
            &inputs,
        )
        .expect("set_setting");
    let report: SyncRunReport = serde_json::from_value(val).expect("decode SyncRunReport");
    assert_eq!(report.targets.len(), 1);
    assert_eq!(report.targets[0].target_id, "kylver.kitty");
    assert_eq!(report.targets[0].files_written, 1);

    let kitty_theme = fs::read_to_string(cfg.join("kitty/kylver-theme.conf")).expect("read");
    assert!(kitty_theme.contains("palette_style muted"));
    // Editors target gsettings was NOT mutated again!
    assert_eq!(reloader.recorded_gsettings_writes().len(), 1);

    // Invalid enum value is rejected
    let err = svc
        .set_target_setting(
            "kylver.kitty",
            "palette_style",
            serde_json::Value::String("neon-invalid".to_owned()),
        )
        .expect_err("invalid enum must fail");
    assert!(matches!(err, ServiceError::InvalidArgs(_)));

    // Descriptors expose schema, defaults, and resolved user settings
    let descriptors = svc.plugin_descriptors();
    let kitty_desc = descriptors
        .iter()
        .find(|d| d.id == "kylver.kitty")
        .expect("kitty descriptor");
    assert_eq!(kitty_desc.settings_schema.len(), 3);
    assert_eq!(
        kitty_desc.resolved_settings.get("palette_style"),
        Some(&serde_json::Value::String("muted".to_owned()))
    );
}

#[test]
fn handle_ipc_command_rejects_global_inherit_tone() {
    let fx = TestFixture::new();
    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_service(MockDetectEnv::default(), reloader);
    let inputs = SyncRuntimeInputs::default();

    let err = svc
        .handle_ipc_command(
            &SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Inherit,
            },
            &inputs,
        )
        .expect_err("global inherit tone must be rejected");
    assert!(matches!(err, ServiceError::InvalidArgs(_)));

    let global_err = svc
        .handle_ipc_command(
            &SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Darker,
            },
            &inputs,
        )
        .expect_err("global tone mutation must be rejected");
    assert!(
        matches!(global_err, ServiceError::InvalidArgs(ref msg) if msg.contains("Appearance")),
        "unexpected error: {global_err:?}"
    );
    assert_eq!(svc.default_tone(), ThemeTone::Default);
}

#[test]
fn sync_config_clamps_debounce_handles_inherit_tone_and_roundtrips_settings() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("sync.toml");

    let parsed = SyncConfig::from_toml_str(
        r#"
enabled = true
auto_sync_on_change = false
debounce_ms = 5
tone = "darker"
trusted_exec_targets = [" user.a ", "user.a", ""]

[targets."kylver.kitty"]
mode = "enabled"
tone = "inherit"

[targets."kylver.kitty".settings]
sync_font = false
opacity_override = 0.85
tags = ["one", "two"]
"#,
    )
    .expect("parse sync.toml");

    assert_eq!(parsed.debounce_ms, MIN_SYNC_DEBOUNCE_MS);
    assert_eq!(parsed.trusted_exec_targets, vec!["user.a".to_owned()]);
    let kitty = parsed.targets.get("kylver.kitty").expect("kitty target");
    assert_eq!(kitty.mode, Some(SyncTargetMode::Enabled));
    assert_eq!(kitty.tone, None);
    assert_eq!(kitty.settings["sync_font"], serde_json::json!(false));

    parsed.save_to_path(&cfg_path).expect("save sync.toml");
    let reloaded = SyncConfig::load_from_path(&cfg_path).expect("reload sync.toml");
    assert_eq!(reloaded, parsed);

    let high = SyncConfig::from_toml_str("debounce_ms = 999999\n").expect("high debounce");
    assert_eq!(high.debounce_ms, MAX_SYNC_DEBOUNCE_MS);
}

const DBUS_ONLY: PluginFixture = PluginFixture {
    source: ManifestSource::User,
    dir_name: "user.dbusonly",
    manifest: r#"
id = "user.dbusonly"
name = "D-Bus Only Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "auto"

[detect]
binaries = ["dbus-app-missing"]

[permissions]
writes = ["$XDG_CONFIG_HOME/dbusonly/app.conf"]
dbus = [{ destination = "org.example.App", path = "/org/example/App", interface = "org.example.App", method = "Reload" }]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = { { kind = "write", path = "$XDG_CONFIG_HOME/dbusonly/app.conf", content = "written\n" } },
    }
end
return Sync
"#,
};

#[test]
fn bug13_and_nit29_ipc_does_not_run_inactive_targets_and_uses_commands_includes_dbus() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    fx.write_plugin(&DBUS_ONLY);

    let reloader = Arc::new(MockReloadRunner::new());
    // Neither kitty nor dbus-app-missing is detected!
    let svc = fx.build_service(MockDetectEnv::default(), reloader);
    let inputs = SyncRuntimeInputs::default();

    // NIT-29: uses_commands must be true for a plugin declaring only permissions.dbus!
    let dbus_desc = svc
        .plugin_descriptors()
        .into_iter()
        .find(|d| d.id == "user.dbusonly")
        .expect("dbusonly descriptor");
    assert!(dbus_desc.uses_commands);

    let kitty_theme = fx
        .xdg
        .config_home()
        .expect("cfg")
        .join("kitty/kylver-theme.conf");

    // BUG-13: SetSetting / SetTone / ResetSettings on an undetected (inactive) auto target must NOT run or write files!
    let set_val = svc
        .handle_ipc_command(
            &SyncCommand::SetSetting {
                target: "kylver.kitty".to_owned(),
                key: "sync_font".to_owned(),
                value: serde_json::json!(false),
            },
            &inputs,
        )
        .expect("set setting");
    let report: SyncRunReport = serde_json::from_value(set_val).expect("parse report");
    assert!(report.targets.is_empty());
    assert!(!kitty_theme.exists());

    let tone_val = svc
        .handle_ipc_command(
            &SyncCommand::SetTone {
                target: Some("kylver.kitty".to_owned()),
                tone: SyncToneOverride::Darker,
            },
            &inputs,
        )
        .expect("set tone");
    let tone_report: SyncRunReport = serde_json::from_value(tone_val).expect("parse report");
    assert!(tone_report.targets.is_empty());
    assert!(!kitty_theme.exists());

    let reset_val = svc
        .handle_ipc_command(
            &SyncCommand::ResetSettings {
                target: "kylver.kitty".to_owned(),
            },
            &inputs,
        )
        .expect("reset settings");
    let reset_report: SyncRunReport = serde_json::from_value(reset_val).expect("parse report");
    assert!(reset_report.targets.is_empty());
    assert!(!kitty_theme.exists());

    // Even if the target is explicitly enabled, disabling global `enabled` prevents IPC mutations from running it.
    svc.set_enabled(false).expect("disable global");
    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Enabled,
        },
        &inputs,
    )
    .expect("set mode while globally disabled");
    assert!(!kitty_theme.exists());
}

#[test]
fn mutate_config_refuses_malformed_sync_toml_and_preserves_values_after_repair() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    let reloader = Arc::new(MockReloadRunner::new());
    fs::create_dir_all(fx.config_path.parent().expect("cfg parent")).expect("mkdir");
    let broken = "tone = \"contrast\"\ndebounce_ms = 250\n[broken\n";
    fs::write(&fx.config_path, broken).expect("write broken sync.toml");

    let svc = fx.build_service(MockDetectEnv::default(), reloader);
    assert!(svc.set_enabled(false).is_err());
    assert_eq!(fs::read_to_string(&fx.config_path).expect("read"), broken);

    fs::write(&fx.config_path, "tone = \"contrast\"\ndebounce_ms = 250\n").expect("repair");
    let updated = svc.set_enabled(false).expect("save after repair");
    assert!(!updated.enabled);
    assert_eq!(updated.debounce_ms, 250);
}

fn assert_config_flags(svc: &SyncService, enabled: bool, auto_sync: bool) {
    let cfg = svc.config();
    assert_eq!(cfg.enabled, enabled);
    assert_eq!(cfg.auto_sync_on_change, auto_sync);
}

fn assert_config_error_path(svc: &SyncService, expected_path: &Path) {
    let (err_path, err_msg) = svc.config_error().expect("config error recorded");
    assert_eq!(err_path, expected_path);
    assert!(!err_msg.is_empty());
}

fn setup_kitty_with_sync_toml(fx: &TestFixture, contents: &str) -> (PathBuf, SyncService) {
    fx.write_plugin(&KITTY);
    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let theme_file = kitty_dir.join("kylver-theme.conf");
    fs::create_dir_all(fx.config_path.parent().expect("cfg parent")).expect("mkdir cfg");
    fs::write(&fx.config_path, contents).expect("write sync.toml");
    let svc = fx.build_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::new(MockReloadRunner::new()),
    );
    (theme_file, svc)
}

#[test]
fn missing_sync_toml_uses_enabled_defaults_without_error() {
    let fx = TestFixture::new();
    let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));

    assert_config_flags(&svc, true, true);
    assert!(svc.config_error().is_none());
    let snap = svc.status_snapshot();
    assert!((snap.enabled, snap.auto_sync_on_change) == (true, true));
}

#[test]
fn cold_start_malformed_sync_toml_pauses_sync_and_restores_opt_out_after_repair() {
    let fx = TestFixture::new();
    let (theme_file, svc) = setup_kitty_with_sync_toml(
        &fx,
        "enabled = false\nauto_sync_on_change = false\n[unfinished\n",
    );
    let inputs = SyncRuntimeInputs::default();

    assert_config_flags(&svc, false, false);
    assert_config_error_path(&svc, &fx.config_path);
    assert!(!svc.should_auto_sync(None) && !svc.should_auto_sync(Some("kylver.kitty")));
    let snap = svc.status_snapshot();
    assert!((snap.enabled, snap.auto_sync_on_change) == (false, false));

    let report = svc.run(None, false, &inputs).expect("run paused");
    assert!(report.targets.is_empty());
    let auto_report = svc
        .run_if_auto_sync(None, &inputs)
        .expect("auto run paused");
    assert!(auto_report.targets.is_empty() && !theme_file.exists());

    fs::write(
        &fx.config_path,
        "enabled = false\nauto_sync_on_change = false\n",
    )
    .expect("repair opt-out");
    let repaired = svc.reload_config().expect("reload repaired");
    assert!((!repaired.enabled, !repaired.auto_sync_on_change) == (true, true));
    assert!(svc.config_error().is_none());
    assert_config_flags(&svc, false, false);
}

#[test]
fn hot_reload_malformed_sync_toml_retains_last_good_and_pauses_auto_sync() {
    let fx = TestFixture::new();
    let (theme_file, svc) = setup_kitty_with_sync_toml(
        &fx,
        "enabled = true\nauto_sync_on_change = true\ntone = \"contrast\"\n",
    );
    let inputs = SyncRuntimeInputs::default();
    assert!(svc.should_auto_sync(None));

    fs::write(
        &fx.config_path,
        "enabled = false\nauto_sync_on_change = false\n[unfinished\n",
    )
    .expect("corrupt sync.toml");
    assert!(svc.reload_config().is_err());

    assert_config_flags(&svc, true, true);
    assert_config_error_path(&svc, &fx.config_path);
    assert!(!svc.should_auto_sync(None));
    let paused = svc.run_if_auto_sync(None, &inputs).expect("paused");
    assert!(paused.targets.is_empty() && !theme_file.exists());

    fs::write(
        &fx.config_path,
        "enabled = false\nauto_sync_on_change = false\ntone = \"contrast\"\n",
    )
    .expect("repair sync.toml");
    let _repaired = svc.reload_config().expect("reload repaired");
    assert_config_flags(&svc, false, false);
    assert!(svc.config_error().is_none());
}

#[test]
fn load_from_path_errors_when_sync_toml_is_a_directory() {
    let tmp = TempDir::new().expect("tempdir");
    let dir_path = tmp.path().join("sync.toml");
    fs::create_dir(&dir_path).expect("mkdir sync.toml");
    assert!(SyncConfig::load_from_path(&dir_path).is_err());
}

#[test]
fn legacy_global_tone_field_is_ignored_and_runtime_tone_yields_to_override() {
    let legacy = SyncConfig::from_toml_str("enabled = true\ntone = \"obsolete-value\"\n")
        .expect("legacy global tone must be ignored");
    assert!(legacy.enabled);
    assert!(
        !legacy
            .to_toml_string_pretty()
            .expect("serialize")
            .contains("tone =")
    );

    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let theme_file = kitty_dir.join("kylver-theme.conf");
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::new(MockReloadRunner::new()),
    );

    let darker_inputs = SyncRuntimeInputs::default().with_tone(ThemeTone::Darker);
    svc.run(None, false, &darker_inputs)
        .expect("sync with darker appearance tone");
    assert!(
        fs::read_to_string(&theme_file)
            .expect("read")
            .contains("# tone=darker")
    );

    svc.set_target_tone("kylver.kitty", SyncToneOverride::Contrast)
        .expect("override kitty tone");
    svc.run(None, false, &darker_inputs)
        .expect("sync with override");
    assert!(
        fs::read_to_string(&theme_file)
            .expect("read")
            .contains("# tone=contrast")
    );
}
