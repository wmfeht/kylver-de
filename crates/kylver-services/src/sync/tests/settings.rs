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
    let svc = fx.build_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    // Default tone
    svc.run(None, false, &inputs).expect("default sync");
    let default_content = fs::read_to_string(&theme_file).expect("read default");
    assert!(default_content.contains("# tone=default"));

    // Global darker tone
    svc.set_global_tone(ThemeTone::Darker).expect("set darker");
    svc.run(None, false, &inputs).expect("darker sync");
    let darker_content = fs::read_to_string(&theme_file).expect("read darker");
    assert!(darker_content.contains("# tone=darker"));
    assert_ne!(default_content, darker_content);

    // Global lighter tone
    svc.set_global_tone(ThemeTone::Lighter)
        .expect("set lighter");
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

    // Verify persisted sync.toml round-trips tone settings cleanly
    let persisted = SyncConfig::load_from_path(&fx.config_path).expect("load sync.toml");
    assert_eq!(persisted.tone, ThemeTone::Lighter);
    assert_eq!(
        persisted.targets.get("kylver.kitty").and_then(|t| t.tone),
        Some(ThemeTone::Contrast)
    );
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
    let svc = fx.build_service(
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
    assert_eq!(updated.tone, ThemeTone::Contrast);
    assert_eq!(updated.debounce_ms, 250);
}

fn setup_kitty_sentinel(fx: &TestFixture) -> (PathBuf, Arc<MockReloadRunner>, SyncService) {
    fx.write_plugin(&KITTY);
    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let theme_file = kitty_dir.join("kylver-theme.conf");
    fs::write(&theme_file, "# sentinel\n").expect("write sentinel");
    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_service(MockDetectEnv::default(), Arc::clone(&reloader));
    (theme_file, reloader, svc)
}

fn assert_empty_sync_report(svc: &SyncService, cmd: &SyncCommand, inputs: &SyncRuntimeInputs) {
    let val = svc
        .handle_ipc_command(cmd, inputs)
        .expect("deferred command");
    assert!(
        serde_json::from_value::<SyncRunReport>(val)
            .expect("decode report")
            .targets
            .is_empty()
    );
}

fn deferred_kitty_commands() -> [SyncCommand; 4] {
    [
        SyncCommand::SetTone {
            target: Some("kylver.kitty".to_owned()),
            tone: SyncToneOverride::Darker,
        },
        SyncCommand::SetSetting {
            target: "kylver.kitty".to_owned(),
            key: "palette_style".to_owned(),
            value: serde_json::json!("muted"),
        },
        SyncCommand::ResetSettings {
            target: "kylver.kitty".to_owned(),
        },
        SyncCommand::SetTone {
            target: None,
            tone: SyncToneOverride::Lighter,
        },
    ]
}

#[test]
fn ipc_commands_defer_writes_and_track_pending_until_run_when_auto_sync_disabled() {
    let fx = TestFixture::new();
    let (theme_file, reloader, svc) = setup_kitty_sentinel(&fx);
    let inputs = SyncRuntimeInputs::default();

    svc.set_enabled(true).expect("enable master sync");
    svc.set_auto_sync(false).expect("disable auto sync");
    assert!(!svc.has_pending_changes());
    assert!(!svc.should_auto_sync(None));
    assert!(!svc.should_auto_sync(Some("kylver.kitty")));

    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Enabled,
        },
        &inputs,
    )
    .expect("set mode");
    assert_eq!(
        fs::read_to_string(&theme_file).expect("read"),
        "# sentinel\n"
    );
    assert!(svc.pending_targets().contains("kylver.kitty"));

    for cmd in deferred_kitty_commands() {
        assert_empty_sync_report(&svc, &cmd, &inputs);
        assert_eq!(
            fs::read_to_string(&theme_file).expect("read"),
            "# sentinel\n"
        );
    }
    assert!(reloader.recorded_signals().is_empty());

    let run_target = SyncCommand::Run {
        target: Some("kylver.kitty".to_owned()),
        force: true,
    };
    let val = svc
        .handle_ipc_command(&run_target, &inputs)
        .expect("run target");
    let report: SyncRunReport = serde_json::from_value(val).expect("decode report");
    assert_eq!(report.targets.len(), 1);
    assert_contains(
        &fs::read_to_string(&theme_file).expect("read updated"),
        &["# tone=darker", "palette_style semantic"],
    );
    assert!(!svc.pending_targets().contains("kylver.kitty"));
    assert!(svc.has_pending_changes(), "global pending tone remains");

    let run_all = SyncCommand::Run {
        target: None,
        force: false,
    };
    svc.handle_ipc_command(&run_all, &inputs).expect("run all");
    assert!(!svc.has_pending_changes());
    assert!(svc.pending_targets().is_empty());
}

#[test]
fn disabling_target_clears_pending_and_auto_sync_on_enables_immediate_set_mode() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);

    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let theme_file = kitty_dir.join("kylver-theme.conf");
    let sentinel = "# sentinel\n";
    fs::write(&theme_file, sentinel).expect("write sentinel");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_service(MockDetectEnv::default(), reloader);
    let inputs = SyncRuntimeInputs::default();

    svc.set_auto_sync(false).expect("disable auto sync");
    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Enabled,
        },
        &inputs,
    )
    .expect("enable while auto-sync off");
    assert!(svc.pending_targets().contains("kylver.kitty"));
    assert_eq!(fs::read_to_string(&theme_file).expect("read"), sentinel);

    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Disabled,
        },
        &inputs,
    )
    .expect("disable pending target");
    assert!(!svc.has_pending_changes());
    assert_eq!(fs::read_to_string(&theme_file).expect("read"), sentinel);

    svc.set_auto_sync(true).expect("enable auto sync");
    assert!(svc.should_auto_sync(None));
    assert!(!svc.should_auto_sync(Some("kylver.kitty")));
    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Enabled,
        },
        &inputs,
    )
    .expect("enable while auto-sync on");
    assert!(svc.should_auto_sync(Some("kylver.kitty")));
    let synced = fs::read_to_string(&theme_file).expect("read synced");
    assert!(synced.contains("# tone=default"));
    assert!(!svc.has_pending_changes());
}
