// SPDX-License-Identifier: MIT

use super::*;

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

fn deferred_kitty_commands() -> [SyncCommand; 3] {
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
    ]
}

const FAILING_TARGET: PluginFixture = PluginFixture {
    source: ManifestSource::User,
    dir_name: "user.failing",
    manifest: r#"
id = "user.failing"
name = "Failing Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "auto"

[permissions]
writes = ["$XDG_CONFIG_HOME/failing/app.conf"]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(_ctx)
    error("boom")
end
return Sync
"#,
};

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
    let deferred_global = svc
        .run_if_auto_sync(
            None,
            &inputs.clone().with_tone(kylver_tokens::ThemeTone::Lighter),
        )
        .expect("deferred global sync");
    assert!(deferred_global.targets.is_empty());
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
    let (theme_file, _reloader, svc) = setup_kitty_sentinel(&fx);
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
    assert_eq!(
        fs::read_to_string(&theme_file).expect("read"),
        "# sentinel\n"
    );

    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Disabled,
        },
        &inputs,
    )
    .expect("disable pending target");
    assert!(!svc.has_pending_changes());
    assert_eq!(
        fs::read_to_string(&theme_file).expect("read"),
        "# sentinel\n"
    );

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

#[test]
fn pausing_master_sync_preserves_pending_target_until_disabled() {
    let fx = TestFixture::new();
    let (theme_file, reloader, svc) = setup_kitty_sentinel(&fx);
    let inputs = SyncRuntimeInputs::default();

    svc.set_enabled(true).expect("enable master sync");
    svc.set_auto_sync(false).expect("disable auto sync");
    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Enabled,
        },
        &inputs,
    )
    .expect("enable pending target");
    assert!(svc.pending_targets().contains("kylver.kitty"));

    svc.set_enabled(false).expect("pause master sync");
    assert_empty_sync_report(
        &svc,
        &SyncCommand::SetTone {
            target: Some("kylver.kitty".to_owned()),
            tone: SyncToneOverride::Darker,
        },
        &inputs,
    );
    assert_empty_sync_report(
        &svc,
        &SyncCommand::SetSetting {
            target: "kylver.kitty".to_owned(),
            key: "palette_style".to_owned(),
            value: serde_json::json!("muted"),
        },
        &inputs,
    );
    assert_empty_sync_report(
        &svc,
        &SyncCommand::ResetSettings {
            target: "kylver.kitty".to_owned(),
        },
        &inputs,
    );
    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Enabled,
        },
        &inputs,
    )
    .expect("re-affirm enabled while paused");
    assert!(svc.pending_targets().contains("kylver.kitty"));
    assert_eq!(
        fs::read_to_string(&theme_file).expect("read sentinel"),
        "# sentinel\n"
    );
    assert!(reloader.recorded_signals().is_empty());

    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Disabled,
        },
        &inputs,
    )
    .expect("disable pending target while paused");
    assert!(!svc.pending_targets().contains("kylver.kitty"));
    assert!(!svc.has_pending_changes());
}

#[test]
fn conflict_run_retains_pending_until_force_synced() {
    let fx = TestFixture::new();
    let (theme_file, _reloader, svc) = setup_kitty_sentinel(&fx);
    let inputs = SyncRuntimeInputs::default();

    svc.set_enabled(true).expect("enable master sync");
    svc.set_auto_sync(false).expect("disable auto sync");
    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Enabled,
        },
        &inputs,
    )
    .expect("enable kitty");
    svc.run(Some("kylver.kitty"), true, &inputs)
        .expect("initial owned sync");
    fs::write(&theme_file, "# manual edit\n").expect("create conflict");

    assert_empty_sync_report(
        &svc,
        &SyncCommand::SetTone {
            target: Some("kylver.kitty".to_owned()),
            tone: SyncToneOverride::Contrast,
        },
        &inputs,
    );
    let deferred_global = svc
        .run_if_auto_sync(
            None,
            &inputs.clone().with_tone(kylver_tokens::ThemeTone::Darker),
        )
        .expect("deferred global sync");
    assert!(deferred_global.targets.is_empty());

    let single = svc
        .run(Some("kylver.kitty"), false, &inputs)
        .expect("conflicting single run");
    assert_eq!(single.targets[0].status, SyncTargetState::Conflict);
    assert!(svc.pending_targets().contains("kylver.kitty"));

    let global = svc
        .run(None, false, &inputs)
        .expect("conflicting global run");
    assert_eq!(global.targets[0].status, SyncTargetState::Conflict);
    assert!(svc.pending_targets().contains("kylver.kitty"));
    assert!(
        SyncLedger::load_from_path(&fx.ledger_path)
            .expect("load ledger")
            .pending_global
    );

    let forced = svc
        .run(Some("kylver.kitty"), true, &inputs)
        .expect("force sync kitty");
    assert_eq!(forced.targets[0].status, SyncTargetState::Ok);
    assert!(!svc.pending_targets().contains("kylver.kitty"));
    assert!(
        SyncLedger::load_from_path(&fx.ledger_path)
            .expect("load ledger")
            .pending_global
    );

    svc.run(None, false, &inputs).expect("clear global pending");
    assert!(!svc.has_pending_changes());
    assert!(
        fs::read_to_string(&theme_file)
            .expect("read synced")
            .contains("# tone=contrast")
    );
}

#[test]
fn error_run_retains_pending_state() {
    let fx = TestFixture::new();
    let (_theme_file, _reloader, svc) = setup_kitty_sentinel(&fx);
    fx.write_plugin(&FAILING_TARGET);
    svc.reload_plugins();
    let inputs = SyncRuntimeInputs::default();

    svc.set_enabled(true).expect("enable master sync");
    svc.set_auto_sync(false).expect("disable auto sync");
    svc.handle_ipc_command(
        &SyncCommand::SetMode {
            target: "user.failing".to_owned(),
            mode: SyncTargetMode::Enabled,
        },
        &inputs,
    )
    .expect("queue failing target");
    let deferred_global = svc
        .run_if_auto_sync(
            None,
            &inputs.clone().with_tone(kylver_tokens::ThemeTone::Lighter),
        )
        .expect("deferred global sync");
    assert!(deferred_global.targets.is_empty());

    let single_err = svc
        .run(Some("user.failing"), false, &inputs)
        .expect("single error run");
    assert_eq!(single_err.targets[0].status, SyncTargetState::Error);
    assert!(svc.pending_targets().contains("user.failing"));

    let global_err = svc.run(None, false, &inputs).expect("global error run");
    assert!(
        global_err
            .targets
            .iter()
            .any(|t| t.target_id == "user.failing" && t.status == SyncTargetState::Error)
    );
    assert!(svc.pending_targets().contains("user.failing"));
    assert!(
        SyncLedger::load_from_path(&fx.ledger_path)
            .expect("load ledger")
            .pending_global
    );
}
