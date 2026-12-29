// SPDX-License-Identifier: MIT

use super::*;

const COMMAND: PluginFixture = PluginFixture {
    source: ManifestSource::User,
    dir_name: "user.tmux",
    manifest: r#"
id = "user.tmux"
name = "User Tmux"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "cli"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/tmux/kylver.conf"]
commands = [{ program = "tmux", args_prefix = ["source-file"] }]
"#,
    script: r##"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            { kind = "write", path = "$XDG_CONFIG_HOME/tmux/kylver.conf", content = "# " .. ctx.theme.tone .. "\n" },
        },
        reload = {
            { kind = "command", program = "tmux", args = { "source-file", "kylver.conf" } },
        },
    }
end
return Sync
"##,
};

#[test]
fn proc_scanner_filters_by_uid_exact_comm_and_excludes_self_pid() {
    let tmp = TempDir::new().expect("tempdir");
    let proc_root = tmp.path();

    // Matching process (same UID, exact comm)
    fs::create_dir_all(proc_root.join("1001")).expect("mkdir");
    fs::write(proc_root.join("1001/comm"), "kitty\n").expect("write");
    fs::write(
        proc_root.join("1001/status"),
        "Name:\tkitty\nUid:\t1000\t1000\t1000\t1000\n",
    )
    .expect("write");

    // Self PID (must be excluded)
    fs::create_dir_all(proc_root.join("1002")).expect("mkdir");
    fs::write(proc_root.join("1002/comm"), "kitty\n").expect("write");
    fs::write(
        proc_root.join("1002/status"),
        "Uid:\t1000\t1000\t1000\t1000\n",
    )
    .expect("write");

    // Different UID (must be excluded)
    fs::create_dir_all(proc_root.join("1003")).expect("mkdir");
    fs::write(proc_root.join("1003/comm"), "kitty\n").expect("write");
    fs::write(proc_root.join("1003/status"), "Uid:\t0\t0\t0\t0\n").expect("write");

    // Prefix-only comm (must NOT match)
    fs::create_dir_all(proc_root.join("1004")).expect("mkdir");
    fs::write(proc_root.join("1004/comm"), "kitty-kitten\n").expect("write");
    fs::write(
        proc_root.join("1004/status"),
        "Uid:\t1000\t1000\t1000\t1000\n",
    )
    .expect("write");

    let pids = find_matching_pids_in(proc_root, "kitty", 1000, 1002).expect("scan");
    assert_eq!(pids, vec![1001]);
}

#[test]
fn untrusted_user_plugin_command_reload_is_blocked_unless_trusted() {
    let fx = TestFixture::new();
    fx.write_plugin(&COMMAND);

    let reloader = Arc::new(MockReloadRunner::new());
    let svc = fx.build_opted_in_service(MockDetectEnv::default(), Arc::clone(&reloader));
    let inputs = SyncRuntimeInputs::default();

    // Untrusted user plugin writes file, but command reload hook is skipped!
    let r1 = svc.run(None, false, &inputs).expect("untrusted run");
    assert_eq!(r1.targets[0].files_written, 1);
    assert_eq!(r1.targets[0].reloads_fired, 0);
    assert!(reloader.recorded_commands().is_empty());

    // Mark trusted in sync.toml and change tone -> now command executes!
    let mut cfg = svc.config();
    cfg.trusted_exec_targets.push("user.tmux".to_owned());
    cfg.save_to_path(&fx.config_path).expect("save trusted");
    svc.reload_config().expect("reload config");
    svc.set_default_tone(ThemeTone::Darker);

    let r2 = svc.run(None, false, &inputs).expect("trusted run");
    assert_eq!(r2.targets[0].files_written, 1);
    assert_eq!(r2.targets[0].reloads_fired, 1);
    let commands = reloader.recorded_commands();
    assert_eq!(commands.len(), 1);
    assert_eq!(reloader.recorded_commands()[0].0, "tmux");
}

#[test]
fn gsettings_formatting_and_comparison_handle_all_scalar_types() {
    assert_eq!(format_gsettings_value(&SyncScalar::Bool(true)), "true");
    assert!(gsettings_values_equal("true\n", &SyncScalar::Bool(true)));
    assert!(!gsettings_values_equal("false\n", &SyncScalar::Bool(true)));

    let integer = SyncScalar::Int(24);
    assert!(gsettings_values_equal("uint32 24\n", &integer));
    assert!(gsettings_values_equal("24\n", &integer));
    assert!(gsettings_values_equal(
        "double 1.25\n",
        &SyncScalar::Float(1.25)
    ));

    let s = SyncScalar::String("prefer-dark".to_owned());
    assert_eq!(format_gsettings_value(&s), "'prefer-dark'");
    assert!(gsettings_values_equal("'prefer-dark'\n", &s));
    assert!(!gsettings_values_equal("'prefer-light'\n", &s));
}

#[cfg(unix)]
#[test]
fn bug7_direct_command_handles_large_output_and_reaps_timeout_without_grandchild_hang() {
    use std::time::{Duration, Instant};

    // >64 KiB stdout (128 KiB) must drain without deadlocking and cap captured bytes at 64 KiB.
    let args_large = vec![
        "-c".to_owned(),
        "head -c 131072 /dev/zero | tr '\\0' 'A'".to_owned(),
    ];
    let start = Instant::now();
    let out = reload::run_direct_command("sh", &args_large, Duration::from_secs(5), true)
        .expect("large output should not deadlock");
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_eq!(out.len(), MAX_RELOAD_PIPE_BYTES);
    assert!(out.bytes().all(|b| b == b'A'));

    // Timeout with a grandchild inheriting stderr must return promptly without waiting on grandchild!
    let args_grandchild = vec!["-c".to_owned(), "(sleep 10) & sleep 10".to_owned()];
    let start_to = Instant::now();
    let err = reload::run_direct_command("sh", &args_grandchild, Duration::from_millis(120), false)
        .expect_err("timed out command must error");
    assert!(
        start_to.elapsed() < Duration::from_secs(2),
        "timeout must not block on grandchild FD inheritance (took {:?})",
        start_to.elapsed()
    );
    assert!(err.to_string().contains("timed out"));
}

#[test]
fn bug8_and_edge23_gsettings_negative_values_and_gvariant_escapes() {
    let neg_int = SyncScalar::Int(-42);
    assert_eq!(format_gsettings_value(&neg_int), "-42");
    assert!(gsettings_values_equal("int32 -42\n", &neg_int));
    assert!(gsettings_values_equal("-42\n", &neg_int));

    let neg_float = SyncScalar::Float(-1.5);
    assert_eq!(format_gsettings_value(&neg_float), "-1.5");
    assert!(gsettings_values_equal("double -1.5\n", &neg_float));

    let tricky = SyncScalar::String("line1\nline2\t'quoted'\\end\r".to_owned());
    let formatted = format_gsettings_value(&tricky);
    assert_eq!(formatted, r"'line1\nline2\t\'quoted\'\\end\r'");
    assert!(gsettings_values_equal(&format!("{formatted}\n"), &tricky));
}
