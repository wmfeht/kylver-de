// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use kylver_services::polkit::{DEFAULT_EXPECT_TTL, ExpectationStore, detect_pkexec_requester_in};

use super::PppApp;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AttributionCase {
    ExpectSanitization,
    ExpectLifecycle,
    StrictArgsAndNonUtf8,
    ExitedAndRecycledAndOrder,
    TruncatedEnviron,
}

pub(super) fn check_attribution(app: &mut PppApp, case: AttributionCase) {
    app.err = match case {
        AttributionCase::ExpectSanitization => check_expect_sanitization(),
        AttributionCase::ExpectLifecycle => check_expect_lifecycle(),
        AttributionCase::StrictArgsAndNonUtf8 => check_strict_args_and_non_utf8(),
        AttributionCase::ExitedAndRecycledAndOrder => check_exited_recycled_and_order(),
        AttributionCase::TruncatedEnviron => check_truncated_environ(),
    }
    .err();
}

fn check_expect_sanitization() -> Result<(), (String, String)> {
    let mut store = ExpectationStore::default();
    let now = Instant::now();
    for bad in [
        "ok\u{200b}zwsp",
        "ok\u{200f}rlm",
        "ok\u{2028}ls",
        "ok\u{2029}ps",
        "ok\u{202a}lre",
        "ok\u{202e}rlo",
        "ok\u{2066}lri",
        "ok\u{2069}pdi",
        "ok\u{feff}bom",
        "ok\nline",
        "ok\0nul",
    ] {
        if store.register("pacman", bad, now).is_ok() {
            return Err((
                "polkit-expect-reason-sanitized".to_owned(),
                format!("accepted forbidden reason {bad:?}"),
            ));
        }
        if store.register(bad, "reason", now).is_ok() {
            return Err((
                "polkit-expect-cmd-sanitized".to_owned(),
                format!("accepted forbidden command {bad:?}"),
            ));
        }
    }
    Ok(())
}

fn check_expect_lifecycle() -> Result<(), (String, String)> {
    let mut store = ExpectationStore::default();
    let t0 = Instant::now();
    store
        .register("pacman -Syu", "first", t0)
        .map_err(|e| ("polkit-expect-reg".to_owned(), format!("{e}")))?;
    store
        .register("pacman -Syu", "second", t0 + Duration::from_secs(1))
        .map_err(|e| ("polkit-expect-reg".to_owned(), format!("{e}")))?;
    let first_take = store.take_matching(
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
        t0 + Duration::from_secs(2),
    );
    let second_take = store.take_matching(
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
        t0 + DEFAULT_EXPECT_TTL - Duration::from_millis(1),
    );
    if first_take.as_deref() != Some("second") || second_take.as_deref() != Some("first") {
        return Err((
            "polkit-expect-lifo".to_owned(),
            format!("unexpected LIFO takes: {first_take:?}, {second_take:?}"),
        ));
    }
    if store
        .take_matching(
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu"),
            t0 + DEFAULT_EXPECT_TTL,
        )
        .is_some()
    {
        return Err((
            "polkit-expect-single-use".to_owned(),
            "expectation was reused".to_owned(),
        ));
    }
    store
        .register("systemctl", "restart", t0)
        .map_err(|e| ("polkit-expect-reg".to_owned(), format!("{e}")))?;
    if store
        .take_matching(Some("/usr/bin/systemctl"), None, t0 + DEFAULT_EXPECT_TTL)
        .is_some()
    {
        return Err((
            "polkit-expect-ttl".to_owned(),
            "expired expectation was returned".to_owned(),
        ));
    }
    Ok(())
}

struct ProcSpec<'a> {
    pid: u32,
    comm: &'a str,
    real_uid: u32,
    ppid: u32,
    state: char,
    starttime: u64,
    cmdline: &'a [u8],
    environ: &'a [u8],
}

fn write_proc(root: &Path, spec: ProcSpec<'_>) -> Result<(), (String, String)> {
    let dir = root.join(spec.pid.to_string());
    fs::create_dir_all(&dir).map_err(|e| ("attr-mkdir".to_owned(), format!("{e}")))?;
    fs::write(dir.join("comm"), format!("{}\n", spec.comm))
        .map_err(|e| ("attr-comm".to_owned(), format!("{e}")))?;
    fs::write(
        dir.join("status"),
        format!(
            "Name:\t{}\nUid:\t{u}\t{u}\t{u}\t{u}\nPPid:\t{}\n",
            spec.comm,
            spec.ppid,
            u = spec.real_uid
        ),
    )
    .map_err(|e| ("attr-status".to_owned(), format!("{e}")))?;
    let pad = vec!["0"; 18].join(" ");
    fs::write(
        dir.join("stat"),
        format!(
            "{} ({}) {} {} {}\n",
            spec.pid, spec.comm, spec.state, pad, spec.starttime
        ),
    )
    .map_err(|e| ("attr-stat".to_owned(), format!("{e}")))?;
    fs::write(dir.join("cmdline"), spec.cmdline)
        .map_err(|e| ("attr-cmdline".to_owned(), format!("{e}")))?;
    fs::write(dir.join("environ"), spec.environ)
        .map_err(|e| ("attr-environ".to_owned(), format!("{e}")))?;
    Ok(())
}

fn check_strict_args_and_non_utf8() -> Result<(), (String, String)> {
    let tmp = tempfile::tempdir().map_err(|e| ("attr-tmp".to_owned(), format!("{e}")))?;
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 10,
            comm: "claude",
            real_uid: 1000,
            ppid: 1,
            state: 'S',
            starttime: 100,
            cmdline: b"claude\0",
            environ: b"CLAUDECODE=1\0",
        },
    )?;
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 11,
            comm: "pkexec",
            real_uid: 1000,
            ppid: 10,
            state: 'S',
            starttime: 200,
            cmdline: b"pkexec\0/usr/bin/visudo\0",
            environ: b"",
        },
    )?;
    if detect_pkexec_requester_in(
        tmp.path(),
        1000,
        Some("/usr/bin/visudo"),
        Some("/usr/bin/visudo -f /etc/sudoers.d/x"),
    )
    .is_some()
    {
        return Err((
            "polkit-attr-strict-args".to_owned(),
            "argless pkexec matched command_line with extra arguments".to_owned(),
        ));
    }
    if detect_pkexec_requester_in(
        tmp.path(),
        1000,
        Some("/usr/bin/visudo"),
        Some("/usr/bin/visudo"),
    )
    .is_none()
    {
        return Err((
            "polkit-attr-exact-match".to_owned(),
            "exact pkexec command failed to attribute".to_owned(),
        ));
    }
    for bad in [
        b"pkexec\0\0/usr/bin/visudo\0".as_slice(),
        b"pkexec\0\xff\0/usr/bin/visudo\0".as_slice(),
        b"pkexec\0--user\0\xff\0/usr/bin/visudo\0".as_slice(),
        b"pkexec\0/usr/bin/visudo\0\xff\0".as_slice(),
    ] {
        fs::write(tmp.path().join("11/cmdline"), bad)
            .map_err(|e| ("attr-write".to_owned(), format!("{e}")))?;
        if detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/visudo"),
            Some("/usr/bin/visudo"),
        )
        .is_some()
        {
            return Err((
                "polkit-attr-non-utf8".to_owned(),
                format!("non-UTF-8 pkexec cmdline attributed: {bad:?}"),
            ));
        }
    }
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 12,
            comm: "wrapper",
            real_uid: 1000,
            ppid: 1,
            state: 'S',
            starttime: 100,
            cmdline: b"\xff\xfe\0claude\0",
            environ: b"",
        },
    )?;
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 13,
            comm: "pkexec",
            real_uid: 1000,
            ppid: 12,
            state: 'S',
            starttime: 200,
            cmdline: b"pkexec\0/usr/bin/visudo\0",
            environ: b"",
        },
    )?;
    fs::write(tmp.path().join("11/cmdline"), b"")
        .map_err(|e| ("attr-clear".to_owned(), format!("{e}")))?;
    if detect_pkexec_requester_in(
        tmp.path(),
        1000,
        Some("/usr/bin/visudo"),
        Some("/usr/bin/visudo"),
    )
    .is_some()
    {
        return Err((
            "polkit-attr-parent-argv0".to_owned(),
            "non-UTF-8 parent argv[0] shifted into claude".to_owned(),
        ));
    }
    Ok(())
}

fn check_exited_recycled_and_order() -> Result<(), (String, String)> {
    let tmp = tempfile::tempdir().map_err(|e| ("attr-tmp".to_owned(), format!("{e}")))?;
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 10,
            comm: "claude",
            real_uid: 1000,
            ppid: 1,
            state: 'S',
            starttime: 400,
            cmdline: b"claude\0",
            environ: b"CLAUDECODE=1\0",
        },
    )?;
    for state in ['Z', 'X', 'x'] {
        write_proc(
            tmp.path(),
            ProcSpec {
                pid: 11,
                comm: "pkexec",
                real_uid: 1000,
                ppid: 10,
                state,
                starttime: 500,
                cmdline: b"pkexec\0/usr/bin/pacman\0-Syu\0",
                environ: b"",
            },
        )?;
        if detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu"),
        )
        .is_some()
        {
            return Err((
                "polkit-attr-exited-state".to_owned(),
                format!("attributed exited state {state}"),
            ));
        }
    }
    // Live pkexec under an exited parent (Z/X/x) must fail closed.
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 11,
            comm: "pkexec",
            real_uid: 1000,
            ppid: 10,
            state: 'S',
            starttime: 500,
            cmdline: b"pkexec\0/usr/bin/pacman\0-Syu\0",
            environ: b"",
        },
    )?;
    for state in ['Z', 'X', 'x'] {
        write_proc(
            tmp.path(),
            ProcSpec {
                pid: 10,
                comm: "claude",
                real_uid: 1000,
                ppid: 1,
                state,
                starttime: 400,
                cmdline: b"claude\0",
                environ: b"CLAUDECODE=1\0",
            },
        )?;
        if detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu"),
        )
        .is_some()
        {
            return Err((
                "polkit-attr-parent-exited-state".to_owned(),
                format!("attributed exited parent state {state}"),
            ));
        }
    }
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 10,
            comm: "claude",
            real_uid: 1000,
            ppid: 1,
            state: 'S',
            starttime: 400,
            cmdline: b"claude\0",
            environ: b"CLAUDECODE=1\0",
        },
    )?;
    // Child starttime < parent starttime => recycled parent PID.
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 11,
            comm: "pkexec",
            real_uid: 1000,
            ppid: 10,
            state: 'S',
            starttime: 300,
            cmdline: b"pkexec\0/usr/bin/pacman\0-Syu\0",
            environ: b"",
        },
    )?;
    if detect_pkexec_requester_in(
        tmp.path(),
        1000,
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
    )
    .is_some()
    {
        return Err((
            "polkit-attr-recycled-parent".to_owned(),
            "attributed recycled parent with starttime > child starttime".to_owned(),
        ));
    }

    // Newer starttime with lower PID wins over older starttime with higher PID.
    let order = tempfile::tempdir().map_err(|e| ("attr-tmp".to_owned(), format!("{e}")))?;
    write_proc(
        order.path(),
        ProcSpec {
            pid: 5,
            comm: "bash",
            real_uid: 1000,
            ppid: 1,
            state: 'S',
            starttime: 10,
            cmdline: b"bash\0",
            environ: b"ANTIGRAVITY_AGENT=1\0",
        },
    )?;
    write_proc(
        order.path(),
        ProcSpec {
            pid: 6,
            comm: "pkexec",
            real_uid: 1000,
            ppid: 5,
            state: 'S',
            starttime: 900,
            cmdline: b"pkexec\0/usr/bin/pacman\0-Syu\0",
            environ: b"",
        },
    )?;
    write_proc(
        order.path(),
        ProcSpec {
            pid: 50,
            comm: "bash",
            real_uid: 1000,
            ppid: 1,
            state: 'S',
            starttime: 10,
            cmdline: b"bash\0",
            environ: b"OPENCODE=1\0",
        },
    )?;
    write_proc(
        order.path(),
        ProcSpec {
            pid: 99,
            comm: "pkexec",
            real_uid: 1000,
            ppid: 50,
            state: 'S',
            starttime: 600,
            cmdline: b"pkexec\0/usr/bin/pacman\0-Syu\0",
            environ: b"",
        },
    )?;
    let got = detect_pkexec_requester_in(
        order.path(),
        1000,
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
    );
    if got.as_ref().map(|r| r.id.as_str()) != Some("antigravity") {
        return Err((
            "polkit-attr-starttime-order".to_owned(),
            format!("expected newest starttime (antigravity), got {got:?}"),
        ));
    }
    Ok(())
}

fn check_truncated_environ() -> Result<(), (String, String)> {
    let tmp = tempfile::tempdir().map_err(|e| ("attr-tmp".to_owned(), format!("{e}")))?;
    let suffix = b"CLAUDECODE=1";
    let mut trunc_env = vec![b'A'; 256 * 1024 - suffix.len() - 1];
    trunc_env.push(0);
    trunc_env.extend_from_slice(suffix);
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 10,
            comm: "bash",
            real_uid: 1000,
            ppid: 1,
            state: 'S',
            starttime: 100,
            cmdline: b"bash\0",
            environ: &trunc_env,
        },
    )?;
    write_proc(
        tmp.path(),
        ProcSpec {
            pid: 11,
            comm: "pkexec",
            real_uid: 1000,
            ppid: 10,
            state: 'S',
            starttime: 200,
            cmdline: b"pkexec\0/usr/bin/pacman\0-Syu\0",
            environ: b"",
        },
    )?;
    if detect_pkexec_requester_in(
        tmp.path(),
        1000,
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
    )
    .is_some()
    {
        return Err((
            "polkit-attr-truncated-env".to_owned(),
            "matched truncated trailing environ entry without NUL terminator".to_owned(),
        ));
    }
    let mut full_env = vec![b'A'; 256 * 1024 - suffix.len() - 2];
    full_env.push(0);
    full_env.extend_from_slice(suffix);
    full_env.push(0);
    fs::write(tmp.path().join("10/environ"), &full_env)
        .map_err(|e| ("attr-env".to_owned(), format!("{e}")))?;
    if detect_pkexec_requester_in(
        tmp.path(),
        1000,
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
    )
    .as_ref()
    .map(|r| r.id.as_str())
        != Some("claude-code")
    {
        return Err((
            "polkit-attr-complete-env".to_owned(),
            "failed to match complete NUL-terminated trailing environ entry".to_owned(),
        ));
    }
    Ok(())
}
