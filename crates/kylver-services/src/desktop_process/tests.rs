// SPDX-License-Identifier: MIT

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tokio::sync::watch;

use super::{
    BWRAP_PATH, BwrapDesktopProcessRunner, DESKTOP_PROCESS_MAX_OUTPUT_BYTES,
    DESKTOP_PROCESS_MAX_TIMEOUT_MS, DesktopProcessOutcome, DesktopProcessProfile,
    DesktopProcessRequest, DesktopProcessRunner, FakeDesktopProcessRunner, build_bwrap_args,
    build_bwrap_command, lookup_desktop_process_profile,
};
use crate::io_host::{BoundedExitReason, BoundedProcessSpec, run_bounded_process};

fn uptime_request() -> DesktopProcessRequest {
    DesktopProcessRequest {
        program: "/usr/bin/uptime".to_owned(),
        args: vec!["--pretty".to_owned()],
        timeout_ms: 2_000,
        max_output_bytes: 4_096,
    }
}

#[test]
fn bwrap_args_enforce_isolation_and_optional_proc() {
    let profile = lookup_desktop_process_profile("/usr/bin/uptime", &["--pretty".to_owned()])
        .expect("uptime profile");
    let tmp = tempfile::tempdir().expect("tempdir");
    fs::create_dir(tmp.path().join("lib")).expect("lib");
    fs::create_dir(tmp.path().join("bin")).expect("bin");
    let args = build_bwrap_args(profile, tmp.path());
    let usr_bind = tmp.path().to_string_lossy().into_owned();
    for flag in [
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
        "--ro-bind",
        usr_bind.as_str(),
        "--tmpfs",
        "--dev",
        "--proc",
        "LC_ALL",
        "C",
        "/usr/bin/uptime",
        "--pretty",
    ] {
        assert!(args.iter().any(|a| a == flag), "missing {flag}: {args:?}");
    }
    let no_proc = DesktopProcessProfile {
        program: "/usr/bin/true",
        args: &[],
        needs_proc: false,
        max_output_bytes: 64,
        max_timeout_ms: 1_000,
    };
    let no_proc_args = build_bwrap_args(&no_proc, tmp.path());
    assert!(!no_proc_args.iter().any(|a| a == "--proc"));

    let cmd = build_bwrap_command(Path::new(BWRAP_PATH), profile, tmp.path());
    assert_eq!(cmd.as_std().get_envs().count(), 0);
    assert!(!args.iter().any(|a| a.contains("/home")));
}

#[tokio::test]
async fn runner_fails_closed_for_missing_profile_and_invalid_bwrap() {
    let (_tx, rx) = watch::channel(false);
    let runner = BwrapDesktopProcessRunner::new();
    let bad = DesktopProcessRequest {
        program: "/usr/bin/sh".to_owned(),
        args: vec!["-c".to_owned(), "echo nope".to_owned()],
        timeout_ms: 1_000,
        max_output_bytes: 1_024,
    };
    let out = runner.run(bad, rx.clone()).await;
    assert!(!out.ok);
    assert_eq!(out.error.as_deref(), Some("profile_missing"));

    let tmp = tempfile::tempdir().expect("tempdir");
    let missing_runner = BwrapDesktopProcessRunner::with_paths(
        tmp.path().join("no-bwrap"),
        Path::new("/usr").into(),
    );
    let out = missing_runner.run(uptime_request(), rx.clone()).await;
    assert!(!out.ok);
    assert_eq!(out.error.as_deref(), Some("sandbox_unavailable"));

    let non_exec = tmp.path().join("bwrap");
    fs::write(&non_exec, b"not executable").expect("write");
    fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).expect("chmod");
    let non_exec_runner = BwrapDesktopProcessRunner::with_paths(non_exec, Path::new("/usr").into());
    let out = non_exec_runner.run(uptime_request(), rx.clone()).await;
    assert!(!out.ok);
    assert_eq!(out.error.as_deref(), Some("sandbox_unavailable"));

    let link = tmp.path().join("bwrap-link");
    std::os::unix::fs::symlink(BWRAP_PATH, &link).expect("symlink");
    let link_runner = BwrapDesktopProcessRunner::with_paths(link, Path::new("/usr").into());
    let out = link_runner.run(uptime_request(), rx.clone()).await;
    assert!(!out.ok);
    assert_eq!(out.error.as_deref(), Some("sandbox_unavailable"));

    let non_canonical = std::path::PathBuf::from("/usr/bin/./bwrap");
    let nc_runner = BwrapDesktopProcessRunner::with_paths(non_canonical, Path::new("/usr").into());
    let out = nc_runner.run(uptime_request(), rx).await;
    assert!(!out.ok);
    assert_eq!(out.error.as_deref(), Some("sandbox_unavailable"));
}

#[tokio::test]
async fn real_bwrap_uptime_smoke_test() {
    if !Path::new(BWRAP_PATH).exists() || !Path::new("/usr/bin/uptime").exists() {
        return;
    }
    let (_tx, rx) = watch::channel(false);
    let runner = BwrapDesktopProcessRunner::new();
    let out = runner.run(uptime_request(), rx).await;
    assert!(out.ok, "unexpected failure: {out:?}");
    assert_eq!(out.exit_code, Some(0));
    assert!(out.stdout.as_deref().unwrap_or_default().starts_with("up "));
}

fn sh_command(script: &str) -> Command {
    let mut cmd = Command::new("/usr/bin/sh");
    cmd.args(["-c", script])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .process_group(0);
    cmd
}

#[tokio::test]
async fn bounded_process_enforces_timeout_and_overflow() {
    let (_tx, rx) = watch::channel(false);
    let timed = run_bounded_process(BoundedProcessSpec {
        command: sh_command("sleep 5"),
        timeout: Duration::from_millis(80),
        max_output_bytes: 1_024,
        cancel: rx.clone(),
    })
    .await
    .expect("timeout run");
    assert_eq!(timed.reason, BoundedExitReason::TimedOut);

    let overflowed = run_bounded_process(BoundedProcessSpec {
        command: sh_command("printf '123456'; printf '789012' >&2"),
        timeout: Duration::from_secs(2),
        max_output_bytes: 8,
        cancel: rx,
    })
    .await
    .expect("overflow run");
    assert_eq!(overflowed.reason, BoundedExitReason::Overflowed);
    assert!(overflowed.stdout.is_empty());
    assert!(overflowed.stderr.is_empty());
}

#[tokio::test]
async fn bounded_process_enforces_cancel_and_nonzero_exit() {
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let handle = tokio::spawn(run_bounded_process(BoundedProcessSpec {
        command: sh_command("sleep 5"),
        timeout: Duration::from_secs(5),
        max_output_bytes: 1_024,
        cancel: cancel_rx,
    }));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = cancel_tx.send(true);
    let cancelled = handle.await.expect("join").expect("cancel run");
    assert_eq!(cancelled.reason, BoundedExitReason::Cancelled);

    let (_tx, rx) = watch::channel(false);
    let failed = run_bounded_process(BoundedProcessSpec {
        command: sh_command("exit 7"),
        timeout: Duration::from_secs(2),
        max_output_bytes: 1_024,
        cancel: rx,
    })
    .await
    .expect("nonzero run");
    assert_eq!(failed.reason, BoundedExitReason::Exited);
    assert_eq!(failed.exit_code, Some(7));
}

#[tokio::test]
async fn bounded_process_reports_drain_timeout_when_pipe_stays_open() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pid_file = tmp.path().join("grandchild.pid");
    let script = format!(
        "printf 'partial'; (sleep 10) & echo $! > '{}'; exit 0",
        pid_file.display()
    );
    let (_tx, rx) = watch::channel(false);
    let done = run_bounded_process(BoundedProcessSpec {
        command: sh_command(&script),
        timeout: Duration::from_secs(2),
        max_output_bytes: 1_024,
        cancel: rx,
    })
    .await
    .expect("drain timeout run");
    assert_eq!(done.reason, BoundedExitReason::DrainTimedOut);
    assert_eq!(done.exit_code, None);
    assert!(done.stdout.is_empty());
    assert!(done.stderr.is_empty());

    let pid_raw: i32 = fs::read_to_string(&pid_file)
        .expect("grandchild pid file")
        .trim()
        .parse()
        .expect("grandchild pid");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let state = fs::read_to_string(format!("/proc/{pid_raw}/stat")).unwrap_or_default();
        let gone_or_zombie = state.is_empty() || state.contains(") Z ");
        if gone_or_zombie {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "grandchild {pid_raw} survived drain timeout: {state}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn fake_runner_covers_outcome_modes_and_caps() {
    let fake = FakeDesktopProcessRunner::new(|req, cancelled| {
        if cancelled {
            return DesktopProcessOutcome::failure("cancelled", 1);
        }
        assert!(req.max_output_bytes <= DESKTOP_PROCESS_MAX_OUTPUT_BYTES);
        assert!(req.timeout_ms <= DESKTOP_PROCESS_MAX_TIMEOUT_MS);
        DesktopProcessOutcome {
            ok: false,
            exit_code: Some(2),
            stdout: None,
            stderr: Some("boom".to_owned()),
            error: Some("nonzero_exit".to_owned()),
            elapsed_ms: 4,
            output_bytes: 4,
        }
    });
    let (tx, rx) = watch::channel(false);
    let res = fake.run(uptime_request(), rx.clone()).await;
    assert!(!res.ok);
    assert_eq!(res.exit_code, Some(2));
    assert_eq!(res.error.as_deref(), Some("nonzero_exit"));

    let _ = tx.send(true);
    let cancelled = fake.run(uptime_request(), rx).await;
    assert_eq!(cancelled.error.as_deref(), Some("cancelled"));
    assert_eq!(fake.recorded_requests().len(), 2);

    let env_check = build_bwrap_command(
        Path::new(BWRAP_PATH),
        lookup_desktop_process_profile("/usr/bin/uptime", &["--pretty".to_owned()])
            .expect("uptime profile"),
        Path::new("/usr"),
    );
    assert!(
        env_check
            .as_std()
            .get_envs()
            .all(|(k, _)| k != OsStr::new("HOME"))
    );
}
