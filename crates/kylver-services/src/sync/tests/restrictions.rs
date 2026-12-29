// SPDX-License-Identifier: MIT

use super::*;

#[cfg(unix)]
#[test]
fn symlink_escape_outside_home_and_into_ssh_are_rejected_before_touching_files() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);

    let outside_file = fx.tmp.path().join("outside-secret.txt");
    fs::write(&outside_file, "DO NOT TOUCH").expect("write outside");

    let home = fx.xdg.home.as_ref().expect("home");
    let ssh_dir = home.join(".ssh");
    fs::create_dir_all(&ssh_dir).expect("mkdir .ssh");
    let ssh_config = ssh_dir.join("config");
    fs::write(&ssh_config, "Host prod\n").expect("write ssh config");

    let cfg = fx.xdg.config_home().expect("cfg");
    let kitty_dir = cfg.join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");

    // Case 1: leaf symlink pointing outside $HOME
    let theme_link = kitty_dir.join("kylver-theme.conf");
    std::os::unix::fs::symlink(&outside_file, &theme_link).expect("symlink outside");

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::clone(&reloader),
    );
    let inputs = SyncRuntimeInputs::default();

    let report = svc.run(None, true, &inputs).expect("run");
    assert_eq!(report.targets[0].status, SyncTargetState::Error);
    assert_eq!(
        fs::read_to_string(&outside_file).expect("read outside"),
        "DO NOT TOUCH"
    );
    assert!(reloader.recorded_signals().is_empty());

    // Case 2: parent directory symlink pointing into ~/.ssh
    fs::remove_dir_all(&kitty_dir).expect("rm kitty");
    std::os::unix::fs::symlink(&ssh_dir, &kitty_dir).expect("symlink kitty -> .ssh");

    let err = verify_safe_write_target(&kitty_dir.join("kylver-theme.conf"), &fx.xdg, false)
        .expect_err("symlink parent into .ssh must be rejected");
    assert!(matches!(err, ServiceError::PermissionDenied(_)));

    let report2 = svc.run(None, true, &inputs).expect("run 2");
    assert_eq!(report2.targets[0].status, SyncTargetState::Error);
    assert!(!ssh_dir.join("kylver-theme.conf").exists());
    assert_eq!(
        fs::read_to_string(&ssh_config).expect("read ssh"),
        "Host prod\n"
    );
}

#[test]
fn sandbox_bounded_reads_support_globs_and_skip_forbidden_or_oversized_files() {
    let fx = TestFixture::new();
    let cfg = fx.xdg.config_home().expect("cfg");
    let app_dir = cfg.join("demoapp");
    fs::create_dir_all(&app_dir).expect("mkdir demoapp");
    fs::write(app_dir.join("a.conf"), "alpha=1\n").expect("write a");
    fs::write(app_dir.join("b.conf"), "beta=2\n").expect("write b");
    fs::write(app_dir.join("ignore.txt"), "nope\n").expect("write txt");
    fs::write(
        app_dir.join("huge.conf"),
        vec![b'x'; MAX_SYNC_READ_BYTES + 64],
    )
    .expect("write huge");

    let files = read_allowed_sync_files(
        &[
            "$XDG_CONFIG_HOME/demoapp/*.conf".to_owned(),
            "$HOME/.ssh/config".to_owned(),
        ],
        &fx.xdg,
    );
    assert_eq!(
        files
            .get("$XDG_CONFIG_HOME/demoapp/a.conf")
            .map(String::as_str),
        Some("alpha=1\n")
    );
    assert_eq!(
        files
            .get("$XDG_CONFIG_HOME/demoapp/b.conf")
            .map(String::as_str),
        Some("beta=2\n")
    );

    check_omitted_files(&files);
}

fn check_omitted_files(files: &BTreeMap<String, String>) {
    assert!(!files.contains_key("$XDG_CONFIG_HOME/demoapp/ignore.txt"));
    assert!(!files.contains_key("$XDG_CONFIG_HOME/demoapp/huge.conf"));
    assert!(!files.contains_key("$HOME/.ssh/config"));
}

#[test]
fn blocker1_fail_closed_source_tagging_and_kylver_data_state_sandbox() {
    let fx = TestFixture::new();
    let arbitrary_dir = fx.tmp.path().join("arbitrary-sync-dir");
    let plugin_dir = arbitrary_dir.join("untrusted.exec");
    fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "untrusted.exec"
name = "Untrusted Exec"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "cli"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/demo/file.conf"]
commands = [{ program = "tmux", args_prefix = ["source-file"] }]
"#,
    )
    .expect("write manifest");
    fs::write(
        plugin_dir.join("sync.luau"),
        r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = { { kind = "write", path = "$XDG_CONFIG_HOME/demo/file.conf", content = "ok\n" } },
        reload = { { kind = "command", program = "tmux", args = { "source-file", "x" } } },
    }
end
return Sync
"#,
    )
    .expect("write script");

    // SyncService::new uses fail-closed classify_sync_dir_source: arbitrary dirs -> User (untrusted).
    let svc = SyncService::new(fx.xdg.clone(), vec![arbitrary_dir]);
    let descs = svc.plugin_descriptors();
    assert_eq!(descs.len(), 1);
    assert_eq!(descs[0].source, ManifestSource::User);
    assert!(!descs[0].trusted_for_commands);

    // Sandbox blocks $XDG_DATA_HOME/kylver and $XDG_STATE_HOME/kylver (even for custom XDG paths).
    let custom_data = fx.xdg.home.as_ref().expect("home").join("custom-data");
    let custom_state = fx.xdg.home.as_ref().expect("home").join("custom-state");
    fs::create_dir_all(&custom_data).expect("mkdir custom data");
    fs::create_dir_all(&custom_state).expect("mkdir custom state");
    let custom_xdg = XdgEnv {
        xdg_data_home: Some(custom_data.clone()),
        xdg_state_home: Some(custom_state.clone()),
        ..fx.xdg.clone()
    };

    let err_data = verify_safe_write_target(
        &custom_data.join("kylver/extensions/evil/manifest.toml"),
        &custom_xdg,
        false,
    )
    .expect_err("kylver data dir must be blocked");
    assert!(matches!(err_data, ServiceError::PermissionDenied(_)));

    let err_state = verify_safe_write_target(
        &custom_state.join("kylver/sync-state.json"),
        &custom_xdg,
        false,
    )
    .expect_err("kylver state dir must be blocked");
    assert!(matches!(err_state, ServiceError::PermissionDenied(_)));
}

#[cfg(unix)]
#[test]
fn bug10_fifo_at_target_path_is_rejected_without_blocking() {
    use std::time::{Duration, Instant};

    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let fifo_path = kitty_dir.join("kylver-theme.conf");

    let status = std::process::Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("spawn mkfifo");
    assert!(status.success(), "mkfifo failed");

    let start = Instant::now();
    let read_err = read_regular_file_bounded_optional(&fifo_path, MAX_SYNC_TARGET_READ_BYTES)
        .expect_err("FIFO read must be rejected");
    assert!(matches!(read_err, ServiceError::PermissionDenied(_)));
    assert!(start.elapsed() < Duration::from_secs(1));

    let backup_err = create_first_touch_backup(&fx.backups_dir, "kylver.kitty", &fifo_path)
        .expect_err("FIFO backup must be rejected");
    assert!(matches!(backup_err, ServiceError::PermissionDenied(_)));

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(MockDetectEnv::default().with_binary("kitty"), reloader);
    let run_start = Instant::now();
    let report = svc
        .run(None, true, &SyncRuntimeInputs::default())
        .expect("run completes without blocking");
    assert!(run_start.elapsed() < Duration::from_secs(2));
    assert_eq!(report.targets[0].status, SyncTargetState::Error);
}
