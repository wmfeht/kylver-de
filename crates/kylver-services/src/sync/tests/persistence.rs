// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn service_hub_offline_and_debounced_theme_trigger_work_cleanly() {
    let offline = crate::ServiceHub::offline();
    assert!(offline.sync().is_offline());
    assert!(offline.sync().status_snapshot().targets.is_empty());

    let tmp = TempDir::new().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(tmp.path());
    let plugin_dir = tmp.path().join("system/sync/kylver.demo");
    fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "kylver.demo"
name = "Demo Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/demo/active.txt"]
"#,
    )
    .expect("write manifest");
    fs::write(
            plugin_dir.join("sync.luau"),
            r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            { kind = "write", path = "$XDG_CONFIG_HOME/demo/active.txt", content = ctx.theme.slug .. "\n" },
        },
    }
end
return Sync
"#,
        )
        .expect("write script");

    // Configure fast debounce (25ms) in isolated sync.toml
    let sync_cfg_path = paths.sync_config.as_ref().expect("sync_config");
    let mut cfg = SyncConfig {
        debounce_ms: MIN_SYNC_DEBOUNCE_MS,
        ..SyncConfig::default()
    };
    cfg.targets.insert(
        "kylver.demo".to_owned(),
        TargetUserConfig {
            mode: Some(SyncTargetMode::Enabled),
            ..TargetUserConfig::default()
        },
    );
    cfg.save_to_path(sync_cfg_path).expect("save sync.toml");

    let hub = crate::ServiceHub::with_paths(paths);
    hub.start_background_watchers();
    hub.apply_theme_preset("tokyo-night").expect("apply preset");

    let output_file = tmp.path().join("config/demo/active.txt");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !output_file.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    hub.stop();
    assert_eq!(
        fs::read_to_string(&output_file).expect("read synced output"),
        "tokyo-night\n"
    );
}

#[test]
fn wave4_blocker1_cross_process_ledger_stays_in_sync_across_instances() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);

    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let kitty_conf = kitty_dir.join("kitty.conf");
    let orig_conf = "font_size 11\n";
    fs::write(&kitty_conf, orig_conf).expect("write kitty.conf");

    // Two completely separate SyncService instances sharing the same XDG dirs & ledger path
    // (simulating kylver-shell-core + kylver-settings or kylverctl in separate processes).
    let svc_a = fx.build_opted_in_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::new(MockReloadRunner::new()),
    );
    let svc_b = fx.build_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::new(MockReloadRunner::new()),
    );

    let inputs = SyncRuntimeInputs::default();

    // Initially both instances see NeverRun.
    assert_eq!(
        svc_a.status_snapshot().targets[0].status,
        SyncTargetState::NeverRun
    );
    assert_eq!(
        svc_b.status_snapshot().targets[0].status,
        SyncTargetState::NeverRun
    );

    // Instance A runs sync and writes sync-state.json.
    let r_a = svc_a.run(None, false, &inputs).expect("run A");
    assert_eq!(r_a.targets[0].status, SyncTargetState::Ok);
    assert_eq!(r_a.targets[0].files_written, 2);

    // Instance B immediately sees fresh ledger state in status_snapshot() & plugin_descriptors().
    let snap_b = svc_b.status_snapshot();
    assert_eq!(snap_b.targets[0].status, SyncTargetState::Ok);
    assert_eq!(snap_b.targets[0].owned_file_count, 2);
    let desc_b = svc_b.plugin_descriptors();
    assert_eq!(desc_b[0].status, SyncTargetState::Ok);
    assert_eq!(desc_b[0].owned_file_count, 2);

    // Instance B preview & run with updated tone succeed with ZERO false conflicts
    // because Instance B reloads Instance A's recorded file hashes before running!
    svc_b.set_default_tone(ThemeTone::Darker);
    let prev_b = svc_b.preview(None, &inputs).expect("preview B");
    assert!(prev_b.targets[0].files.iter().any(|f| f.changed));
    assert!(prev_b.targets[0].files.iter().all(|f| !f.conflict));

    let r_b = svc_b.run(None, false, &inputs).expect("run B");
    assert_eq!(r_b.targets[0].status, SyncTargetState::Ok);
    assert_eq!(r_b.targets[0].files_written, 1);
    assert!(r_b.targets[0].conflicts.is_empty());

    // Instance B reverts cleanly using Instance A's first-touch ownership records.
    let rev_b = svc_b.revert("kylver.kitty").expect("revert B");
    assert_eq!(rev_b.status, SyncTargetState::Ok);
    assert!(!kitty_dir.join("kylver-theme.conf").exists());
    assert_eq!(
        fs::read_to_string(&kitty_conf).expect("read conf"),
        orig_conf
    );

    // Instance A immediately observes the cleared ledger via status_snapshot() & reload_config().
    let snap_a_after = svc_a.status_snapshot();
    assert_eq!(snap_a_after.targets[0].status, SyncTargetState::NeverRun);
    assert_eq!(snap_a_after.targets[0].owned_file_count, 0);
    svc_a
        .reload_config()
        .expect("reload_config reloads ledger too");
    assert_eq!(svc_a.status_snapshot().targets[0].owned_file_count, 0);
}

#[test]
fn wave4_bug5_set_auto_sync_persists_atomically_and_updates_snapshot() {
    let fx = TestFixture::new();
    let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));

    assert!(svc.status_snapshot().auto_sync_on_change);

    let disabled = svc.set_auto_sync(false).expect("set_auto_sync(false)");
    assert!(!disabled.auto_sync_on_change);
    assert!(!svc.status_snapshot().auto_sync_on_change);
    assert!(
        !SyncConfig::load_from_path(&fx.config_path)
            .expect("reload sync.toml")
            .auto_sync_on_change
    );

    let enabled = svc.set_auto_sync(true).expect("set_auto_sync(true)");
    assert!(enabled.auto_sync_on_change);
    assert!(svc.status_snapshot().auto_sync_on_change);
    assert!(
        SyncConfig::load_from_path(&fx.config_path)
            .expect("reload sync.toml")
            .auto_sync_on_change
    );
}

#[test]
fn service_hub_pauses_background_sync_when_sync_toml_is_malformed_on_startup() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(tmp.path());
    let plugin_dir = tmp.path().join("system/sync/kylver.demo");
    fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "kylver.demo"
name = "Demo Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/demo/active.txt"]
"#,
    )
    .expect("write manifest");
    fs::write(
        plugin_dir.join("sync.luau"),
        r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            { kind = "write", path = "$XDG_CONFIG_HOME/demo/active.txt", content = ctx.theme.slug .. "\n" },
        },
    }
end
return Sync
"#,
    )
    .expect("write script");

    let sync_cfg_path = paths.sync_config.clone().expect("sync_config");
    fs::create_dir_all(sync_cfg_path.parent().expect("cfg parent")).expect("mkdir cfg");
    fs::write(
        &sync_cfg_path,
        "enabled = false\nauto_sync_on_change = false\ndebounce_ms = 25\n[unfinished\n",
    )
    .expect("write malformed sync.toml");

    let hub = crate::ServiceHub::with_paths(paths);
    assert!(!hub.sync().config().enabled);
    assert!(!hub.sync().config().auto_sync_on_change);
    assert_eq!(
        hub.sync().config_error().map(|(p, _)| p),
        Some(sync_cfg_path.clone())
    );

    hub.start_background_watchers();
    hub.apply_theme_preset("tokyo-night").expect("apply preset");
    std::thread::sleep(std::time::Duration::from_millis(250));
    hub.stop();

    let output_file = tmp.path().join("config/demo/active.txt");
    assert!(!output_file.exists());

    fs::write(
        &sync_cfg_path,
        "enabled = false\nauto_sync_on_change = false\ndebounce_ms = 25\n",
    )
    .expect("repair sync.toml");
    let repaired = hub.sync().reload_config().expect("reload repaired");
    assert!(!repaired.enabled);
    assert!(!repaired.auto_sync_on_change);
    assert!(hub.sync().config_error().is_none());
}

#[test]
fn service_hub_watches_sync_plugin_created_in_new_subdir_after_cold_start() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(tmp.path());
    let sync_cfg_path = paths.sync_config.clone().expect("sync_config");
    SyncConfig {
        debounce_ms: MIN_SYNC_DEBOUNCE_MS,
        ..SyncConfig::default()
    }
    .save_to_path(&sync_cfg_path)
    .expect("save sync.toml");

    let hub = crate::ServiceHub::with_paths(paths);
    assert!(hub.sync().status_snapshot().targets.is_empty());
    hub.start_background_watchers();

    let plugin_dir = tmp.path().join("config/kylver/sync/kylver.late");
    fs::create_dir_all(&plugin_dir).expect("create new plugin subdir");
    std::thread::sleep(std::time::Duration::from_millis(120));

    fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "kylver.late"
name = "Late Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/late/out.txt"]
"#,
    )
    .expect("write manifest");
    fs::write(
        plugin_dir.join("sync.luau"),
        r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            { kind = "write", path = "$XDG_CONFIG_HOME/late/out.txt", content = "ok\n" },
        },
    }
end
return Sync
"#,
    )
    .expect("write script");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !hub
        .sync()
        .status_snapshot()
        .targets
        .iter()
        .any(|t| t.id == "kylver.late")
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    hub.stop();
    assert!(
        hub.sync()
            .status_snapshot()
            .targets
            .iter()
            .any(|t| t.id == "kylver.late"),
        "sync plugin written into subdir created after startup must be discovered without manual reload"
    );
}
