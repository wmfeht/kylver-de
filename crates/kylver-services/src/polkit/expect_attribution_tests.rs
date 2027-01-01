// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use super::*;

fn make_truncated_80(full: &str) -> String {
    assert!(
        full.len() > PKEXEC_TRUNCATED_LEN,
        "input must exceed 80 bytes: len={}",
        full.len()
    );
    let prefix = &full[..PKEXEC_TRUNC_PREFIX_LEN];
    let suffix = &full[full.len() - PKEXEC_TRUNC_SUFFIX_LEN..];
    let out = format!("{prefix}{PKEXEC_TRUNC_SEP}{suffix}");
    assert_eq!(out.len(), PKEXEC_TRUNCATED_LEN);
    out
}

struct ProcFixture<'a> {
    pid: u32,
    comm: &'a str,
    real_uid: u32,
    eff_uid: u32,
    ppid: u32,
    cmdline: &'a [&'a str],
    environ: &'a [&'a str],
    starttime: u64,
}

fn write_proc(root: &Path, entry: ProcFixture<'_>) {
    let dir = root.join(entry.pid.to_string());
    fs::create_dir_all(&dir).expect("mkdir proc pid");
    fs::write(dir.join("comm"), format!("{}\n", entry.comm)).expect("write comm");
    fs::write(
        dir.join("status"),
        format!(
            "Name:\t{}\nUid:\t{}\t{}\t{}\t{}\nPPid:\t{}\n",
            entry.comm, entry.real_uid, entry.eff_uid, entry.eff_uid, entry.eff_uid, entry.ppid
        ),
    )
    .expect("write status");

    let mut cmd_bytes = Vec::new();
    for arg in entry.cmdline {
        cmd_bytes.extend_from_slice(arg.as_bytes());
        cmd_bytes.push(0);
    }
    fs::write(dir.join("cmdline"), cmd_bytes).expect("write cmdline");

    let mut env_bytes = Vec::new();
    for var in entry.environ {
        env_bytes.extend_from_slice(var.as_bytes());
        env_bytes.push(0);
    }
    fs::write(dir.join("environ"), env_bytes).expect("write environ");

    let mut stat_fields = vec!["0"; 18];
    let start_str = entry.starttime.to_string();
    stat_fields.push(&start_str);
    fs::write(
        dir.join("stat"),
        format!(
            "{} ({}) S {}\n",
            entry.pid,
            entry.comm,
            stat_fields.join(" ")
        ),
    )
    .expect("write stat");
}

fn write_user_proc(
    root: &Path,
    pid: u32,
    comm: &str,
    ppid: u32,
    cmdline: &[&str],
    environ: &[&str],
) {
    write_proc(
        root,
        ProcFixture {
            pid,
            comm,
            real_uid: 1000,
            eff_uid: 1000,
            ppid,
            cmdline,
            environ,
            starttime: u64::from(pid) * 10,
        },
    );
}

fn write_pkexec(root: &Path, pid: u32, real_uid: u32, ppid: u32, cmdline: &[&str], starttime: u64) {
    write_proc(
        root,
        ProcFixture {
            pid,
            comm: "pkexec",
            real_uid,
            eff_uid: 0,
            ppid,
            cmdline,
            environ: &[],
            starttime,
        },
    );
}

fn details(program: Option<&str>, command_line: Option<&str>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(p) = program {
        map.insert("program".to_owned(), p.to_owned());
    }
    if let Some(c) = command_line {
        map.insert("command_line".to_owned(), c.to_owned());
    }
    map
}

fn alice_identity() -> Vec<PolkitIdentity> {
    vec![PolkitIdentity {
        kind: "unix-user".to_owned(),
        uid: Some(1000),
        username: "alice".to_owned(),
    }]
}

#[test]
fn expect_validation_rejects_empty_control_and_oversized_fields() {
    let mut store = ExpectationStore::default();
    let now = Instant::now();
    for (cmd, reason) in [
        ("", "valid"),
        ("   ", "valid"),
        ("pacman", ""),
        ("pacman", "  \t "),
        ("pacman\n-Syu", "valid"),
        ("pacman", "bad\0reason"),
        ("pacman", "bad\rreason"),
    ] {
        assert!(
            store.register(cmd, reason, now).is_err(),
            "expected error for ({cmd:?}, {reason:?})"
        );
    }
    let long_cmd = "a".repeat(1025);
    let long_reason = "b".repeat(257);
    assert!(store.register(&long_cmd, "ok", now).is_err());
    assert!(store.register("pacman", &long_reason, now).is_err());
    assert_eq!(store.len(), 0);
}

#[test]
fn expect_command_matching_covers_exact_bare_path_and_truncation() {
    assert!(command_matches(
        "/usr/bin/pacman -Syu",
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu")
    ));
    assert!(command_matches(
        "pacman",
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu")
    ));
    assert!(command_matches(
        "pacman -Syu",
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu")
    ));
    assert!(command_matches(
        "/usr/bin/pacman",
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu")
    ));
    assert!(command_matches("pacman", Some("/usr/bin/pacman"), None));
    assert!(command_matches(
        "pacman",
        None,
        Some("/usr/bin/pacman -Syu")
    ));
    assert!(command_matches(
        "/opt/my app/tool --flag",
        Some("/opt/my app/tool"),
        Some("/opt/my app/tool --flag")
    ));
    assert!(command_matches(
        "tool --flag",
        Some("/opt/my app/tool"),
        Some("/opt/my app/tool --flag")
    ));

    // Reject mismatches and prefix collisions.
    assert!(!command_matches(
        "pacman",
        Some("/usr/bin/pacman-key"),
        Some("/usr/bin/pacman-key --init")
    ));
    assert!(!command_matches(
        "pacman -Syu",
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Rns foo")
    ));
    assert!(!command_matches(
        "/usr/bin/pacman",
        Some("/usr/local/bin/pacman"),
        Some("/usr/local/bin/pacman -Syu")
    ));
    assert!(!command_matches("pacman", None, None));
    assert!(!command_matches("", Some("/usr/bin/pacman"), None));
    assert!(!command_matches(
        "pacman -Syu",
        Some("/usr/bin/pacman"),
        None
    ));

    // pkexec 80-byte `first38 ... last37` truncation.
    let full = "/usr/bin/systemd-run --unit=kylver-upgrade --property=Description=SystemUpgrade /usr/bin/pacman -Syu";
    let truncated = make_truncated_80(full);
    assert!(command_matches(
        full,
        Some("/usr/bin/systemd-run"),
        Some(&truncated)
    ));
    assert!(command_matches(
        &truncated,
        Some("/usr/bin/systemd-run"),
        Some(&truncated)
    ));

    // Bare command whose expanded full path exceeds 80 bytes.
    let bare = full.strip_prefix("/usr/bin/").expect("strip prefix");
    assert!(bare.len() > PKEXEC_TRUNCATED_LEN);
    assert!(command_matches(
        bare,
        Some("/usr/bin/systemd-run"),
        Some(&truncated)
    ));

    let bare_76 = "env FOO=bar --arg=0123456789abcdefghijklmnopqrstuvwxyz0123456789 --final-run";
    assert!(bare_76.len() <= PKEXEC_TRUNCATED_LEN);
    let expanded_76 = format!("/usr/bin/{bare_76}");
    assert!(expanded_76.len() > PKEXEC_TRUNCATED_LEN);
    let trunc_76 = make_truncated_80(&expanded_76);
    assert!(command_matches(
        bare_76,
        Some("/usr/bin/env"),
        Some(&trunc_76)
    ));

    let wrong_prefix = full.replace("systemd-run", "other-tool!");
    assert!(!command_matches(
        &wrong_prefix,
        Some("/usr/bin/systemd-run"),
        Some(&truncated)
    ));
    let wrong_suffix = full.replace("-Syu", "-Rns");
    assert!(!command_matches(
        &wrong_suffix,
        Some("/usr/bin/systemd-run"),
        Some(&truncated)
    ));

    // Non-80-byte fake ellipsis must not act as a wildcard.
    let fake_trunc = "/usr/bin/systemd-run ... /usr/bin/pacman -Syu";
    assert_ne!(fake_trunc.len(), PKEXEC_TRUNCATED_LEN);
    assert!(!command_matches(
        full,
        Some("/usr/bin/systemd-run"),
        Some(fake_trunc)
    ));

    // Multibyte UTF-8 strings must not panic on byte-boundary slicing.
    let utf8_trunc = format!("{}{}é{}", "é".repeat(19), PKEXEC_TRUNC_SEP, "x".repeat(35));
    assert_eq!(utf8_trunc.len(), PKEXEC_TRUNCATED_LEN);
    assert!(!command_matches(
        "ééééééééééééééééééé-mismatch-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        Some("/usr/bin/tool"),
        Some(&utf8_trunc)
    ));
}

#[test]
fn expect_store_is_single_use_lifo_bounded_and_expires_after_60_seconds() {
    let mut store = ExpectationStore::default();
    let t0 = Instant::now();

    let receipt = store
        .register("pacman -Syu", "First attempt", t0)
        .expect("register first");
    assert_eq!(receipt.ttl_secs, 60);
    store
        .register("pacman -Syu", "Fresh attempt", t0 + Duration::from_secs(5))
        .expect("register second");
    store
        .register("systemctl restart foo", "Restart foo", t0)
        .expect("register other");

    // Non-matching command must not consume anything.
    assert_eq!(
        store.take_matching(
            Some("/usr/bin/mount"),
            Some("/usr/bin/mount /dev/sdb1 /mnt"),
            t0 + Duration::from_secs(10),
        ),
        None
    );
    assert_eq!(store.len(), 3);

    // LIFO: newest matching entry is consumed first and only once.
    assert_eq!(
        store.take_matching(
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu"),
            t0 + Duration::from_secs(10),
        ),
        Some("Fresh attempt".to_owned())
    );
    // Just before 60s TTL expires, earlier entry is still valid.
    assert_eq!(
        store.take_matching(
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu"),
            t0 + Duration::from_secs(59) + Duration::from_millis(999),
        ),
        Some("First attempt".to_owned())
    );
    assert_eq!(
        store.take_matching(
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu"),
            t0 + Duration::from_secs(59) + Duration::from_millis(999),
        ),
        None
    );

    // At exactly 60s TTL, entry is expired and pruned.
    assert_eq!(
        store.take_matching(
            Some("/usr/bin/systemctl"),
            Some("/usr/bin/systemctl restart foo"),
            t0 + DEFAULT_EXPECT_TTL,
        ),
        None
    );
    assert_eq!(store.len(), 0);

    // Queue capacity stays bounded at 32 entries.
    for i in 0..40 {
        store
            .register(&format!("cmd-{i}"), &format!("reason-{i}"), t0)
            .expect("register bounded");
    }
    assert_eq!(store.len(), 32);
    assert_eq!(store.take_matching(Some("/usr/bin/cmd-0"), None, t0), None);
    assert_eq!(
        store.take_matching(Some("/usr/bin/cmd-39"), None, t0),
        Some("reason-39".to_owned())
    );
}

#[test]
fn attribution_detects_coding_agent_env_markers_and_binary_ancestry() {
    let cases = [
        ("CLAUDECODE=1", "claude-code", "Claude Code"),
        ("ANTIGRAVITY_AGENT=1", "antigravity", "Antigravity"),
        ("OPENCODE=1", "opencode", "OpenCode"),
        ("CURSOR_AGENT=1", "cursor", "Cursor"),
        ("CODEX_THREAD_ID=thread-123", "codex", "Codex"),
        ("CODEX_SANDBOX=seatbelt", "codex", "Codex"),
    ];

    for (marker, expected_id, expected_name) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_user_proc(
            tmp.path(),
            10,
            "systemd",
            1,
            &["/usr/lib/systemd/systemd", "--user"],
            &[],
        );
        write_user_proc(
            tmp.path(),
            20,
            "bash",
            10,
            &["bash", "-c", "pkexec /usr/bin/pacman -Syu"],
            &["HOME=/home/alice", marker],
        );
        write_pkexec(
            tmp.path(),
            30,
            1000,
            20,
            &[
                "/usr/bin/pkexec",
                "--disable-internal-agent",
                "--user",
                "root",
                "/usr/bin/pacman",
                "-Syu",
            ],
            300,
        );

        let found = detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu"),
        )
        .unwrap_or_else(|| panic!("expected match for {marker}"));
        assert_eq!(found.id, expected_id);
        assert_eq!(found.name, expected_name);
        assert_eq!(found.pid, Some(20));
    }

    // Binary name refines PID when env marker is on a child shell.
    let tmp = tempfile::tempdir().expect("tempdir");
    write_user_proc(tmp.path(), 10, "claude", 1, &["/usr/bin/claude"], &[]);
    write_user_proc(
        tmp.path(),
        20,
        "bash",
        10,
        &["bash", "-c", "pkexec pacman -Syu"],
        &["CLAUDECODE=1"],
    );
    write_pkexec(
        tmp.path(),
        30,
        1000,
        20,
        &["pkexec", "--user=root", "--", "pacman", "-Syu"],
        300,
    );
    let refined = detect_pkexec_requester_in(
        tmp.path(),
        1000,
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
    )
    .expect("refined requester");
    assert_eq!(refined.id, "claude-code");
    assert_eq!(refined.pid, Some(10));

    // Inner agent env marker wins over an outer parent agent binary.
    let nested = tempfile::tempdir().expect("tempdir");
    write_user_proc(nested.path(), 10, "claude", 1, &["claude"], &[]);
    write_user_proc(nested.path(), 20, "bash", 10, &["bash"], &["OPENCODE=1"]);
    write_pkexec(
        nested.path(),
        30,
        1000,
        20,
        &["pkexec", "pacman", "-Syu"],
        300,
    );
    let inner = detect_pkexec_requester_in(
        nested.path(),
        1000,
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
    )
    .expect("inner requester");
    assert_eq!(inner.id, "opencode");
    assert_eq!(inner.pid, Some(20));
}

#[test]
fn attribution_ignores_false_markers_wrong_uid_cycles_and_malformed_proc() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Normal terminal ancestry with false/inactive markers must return None.
    write_user_proc(
        tmp.path(),
        10,
        "kitty",
        1,
        &["kitty"],
        &["CURSOR_TRACE_ID=xyz", "CLAUDECODE=0", "ANTIGRAVITY_AGENT="],
    );
    write_user_proc(tmp.path(), 20, "bash", 10, &["bash"], &["CLAUDECODE=0"]);
    write_pkexec(
        tmp.path(),
        30,
        1000,
        20,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        300,
    );
    assert_eq!(
        detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu")
        ),
        None
    );

    // Another user's matching pkexec must not be attributed.
    let other_uid = tempfile::tempdir().expect("tempdir");
    write_proc(
        other_uid.path(),
        ProcFixture {
            pid: 40,
            comm: "claude",
            real_uid: 1001,
            eff_uid: 1001,
            ppid: 1,
            cmdline: &["claude"],
            environ: &["CLAUDECODE=1"],
            starttime: 100,
        },
    );
    write_pkexec(
        other_uid.path(),
        41,
        1001,
        40,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        200,
    );
    assert_eq!(
        detect_pkexec_requester_in(
            other_uid.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu")
        ),
        None
    );

    // Parent UID mismatch stops walk before reading another user's environ.
    let boundary = tempfile::tempdir().expect("tempdir");
    write_proc(
        boundary.path(),
        ProcFixture {
            pid: 50,
            comm: "claude",
            real_uid: 0,
            eff_uid: 0,
            ppid: 1,
            cmdline: &["claude"],
            environ: &["CLAUDECODE=1"],
            starttime: 100,
        },
    );
    write_pkexec(
        boundary.path(),
        51,
        1000,
        50,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        200,
    );
    assert_eq!(
        detect_pkexec_requester_in(
            boundary.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu")
        ),
        None
    );

    // PPid cycle terminates cleanly.
    let cycle = tempfile::tempdir().expect("tempdir");
    write_user_proc(cycle.path(), 60, "bash", 61, &["bash"], &[]);
    write_user_proc(cycle.path(), 61, "bash", 60, &["bash"], &[]);
    write_pkexec(
        cycle.path(),
        62,
        1000,
        60,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        200,
    );
    assert_eq!(
        detect_pkexec_requester_in(
            cycle.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu")
        ),
        None
    );

    // Malformed files and non-UTF-8 env entries never panic and still find valid markers.
    let messy = tempfile::tempdir().expect("tempdir");
    let bad_dir = messy.path().join("70");
    fs::create_dir_all(&bad_dir).expect("mkdir");
    fs::write(bad_dir.join("comm"), "pkexec\n").expect("comm");
    fs::write(bad_dir.join("status"), "garbage").expect("status");
    fs::write(messy.path().join("not-a-pid"), "ignored").expect("file");
    write_user_proc(messy.path(), 80, "bash", 1, &["bash"], &[]);
    fs::write(
        messy.path().join("80/environ"),
        [b"BAD=\xff\xfe\0".as_slice(), b"OPENCODE=1\0".as_slice()].concat(),
    )
    .expect("non-utf8 env");
    write_pkexec(
        messy.path(),
        81,
        1000,
        80,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        200,
    );
    fs::write(messy.path().join("81/stat"), "81 (pkexec) malformed").expect("bad stat");
    let found = detect_pkexec_requester_in(
        messy.path(),
        1000,
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
    )
    .expect("found despite non-utf8 env and bad stat");
    assert_eq!(found.id, "opencode");
}

#[test]
fn attribution_prefers_newest_matching_pkexec_and_handles_truncation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let full = "/usr/bin/systemd-run --unit=kylver-upgrade --property=Description=SystemUpgrade /usr/bin/pacman -Syu";
    let truncated = make_truncated_80(full);

    write_user_proc(tmp.path(), 10, "bash", 1, &["bash"], &["CLAUDECODE=1"]);
    write_pkexec(
        tmp.path(),
        11,
        1000,
        10,
        &["pkexec", "systemd-run", "--unit=kylver-upgrade"],
        150,
    );
    let args: Vec<&str> = std::iter::once("pkexec")
        .chain(full.split_whitespace())
        .collect();
    write_pkexec(tmp.path(), 12, 1000, 10, &args, 200);
    write_user_proc(
        tmp.path(),
        20,
        "bash",
        1,
        &["bash"],
        &["ANTIGRAVITY_AGENT=1"],
    );
    write_pkexec(tmp.path(), 21, 1000, 20, &args, 500);

    let found = detect_pkexec_requester_in(
        tmp.path(),
        1000,
        Some("/usr/bin/systemd-run"),
        Some(&truncated),
    )
    .expect("newest matching pkexec");
    assert_eq!(found.id, "antigravity");
    assert_eq!(found.pid, Some(20));

    // Unmatched command line must return None even when a pkexec process exists.
    assert_eq!(
        detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/mount"),
            Some("/usr/bin/mount /dev/sdb1 /mnt")
        ),
        None
    );
}

#[test]
fn agent_populates_requester_and_expect_reason_without_consuming_on_duplicate_cookie() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_user_proc(
        tmp.path(),
        10,
        "bash",
        1,
        &["bash"],
        &["ANTIGRAVITY_AGENT=1"],
    );
    write_pkexec(tmp.path(), 11, 1000, 10, &["pkexec", "pacman", "-Syu"], 200);

    let agent = PolkitAgent::offline_with_proc_root(tmp.path().to_path_buf(), 1000);
    agent
        .expect("pacman -Syu", "Upgrade packages")
        .expect("register expect");

    let prompt_details = details(Some("/usr/bin/pacman"), Some("/usr/bin/pacman -Syu"));
    let _rx1 = agent.enqueue_test_prompt_with_details(
        "c-1",
        "org.freedesktop.policykit.exec",
        "Authenticate to run pacman",
        "dialog-password",
        prompt_details.clone(),
        alice_identity(),
    );

    let active = agent.snapshot().active.expect("active prompt");
    assert_eq!(active.expected_reason.as_deref(), Some("Upgrade packages"));
    assert_eq!(
        active.requester,
        Some(PolkitRequester {
            id: "antigravity".to_owned(),
            name: "Antigravity".to_owned(),
            pid: Some(10),
        })
    );

    // Re-register and confirm duplicate cookie error does not consume the entry.
    agent
        .expect("pacman -Syu", "Second upgrade")
        .expect("register second expect");
    let mut dup_rx = agent.enqueue_test_prompt_with_details(
        "c-1",
        "org.freedesktop.policykit.exec",
        "Duplicate",
        "dialog-password",
        prompt_details.clone(),
        alice_identity(),
    );
    assert!(matches!(
        dup_rx.try_recv(),
        Ok(Err(PolkitDbusError::Failed(_)))
    ));

    let _rx2 = agent.enqueue_test_prompt_with_details(
        "c-2",
        "org.freedesktop.policykit.exec",
        "Authenticate to run pacman",
        "dialog-password",
        prompt_details.clone(),
        alice_identity(),
    );
    let second = agent.snapshot().queue[1].clone();
    assert_eq!(second.expected_reason.as_deref(), Some("Second upgrade"));

    // Third prompt gets no reason because the expectation was single-use.
    let _rx3 = agent.enqueue_test_prompt_with_details(
        "c-3",
        "org.freedesktop.policykit.exec",
        "Authenticate to run pacman",
        "dialog-password",
        prompt_details,
        alice_identity(),
    );
    let third = agent.snapshot().queue[2].clone();
    assert_eq!(third.expected_reason, None);

    // Serde skips optional fields when absent on DriveUnlock.
    let drive_cookie = agent
        .unlock_drive("/dev/nvme0n1p3", "Vault")
        .expect("unlock_drive");
    let drive_prompt = agent
        .snapshot()
        .queue
        .into_iter()
        .find(|p| p.cookie == drive_cookie)
        .expect("drive prompt");
    assert_eq!(drive_prompt.requester, None);
    assert_eq!(drive_prompt.expected_reason, None);
    let json = serde_json::to_value(&drive_prompt).expect("serialize");
    assert!(json.get("requester").is_none());
    assert!(json.get("expected_reason").is_none());
}

#[test]
fn expect_rejects_bidi_line_separator_and_zero_width_chars() {
    let mut store = ExpectationStore::default();
    let now = Instant::now();
    for bad in [
        "ok\u{200b}zwsp",
        "ok\u{200f}rlm",
        "ok\u{2028}ls",
        "ok\u{2029}ps",
        "ok\u{202e}rlo",
        "ok\u{2066}lri",
        "ok\u{2069}pdi",
        "ok\u{feff}bom",
    ] {
        assert!(
            store.register("pacman", bad, now).is_err(),
            "expected reason rejection for {bad:?}"
        );
        assert!(
            store.register(bad, "reason", now).is_err(),
            "expected command rejection for {bad:?}"
        );
    }
}

#[test]
fn attribution_handles_non_utf8_cmdline_strict_args_and_stat_guards() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Non-UTF-8 argv[0] must fail closed instead of shifting `claude` into slot 0.
    write_user_proc(tmp.path(), 10, "wrapper", 1, &["wrapper"], &[]);
    fs::write(tmp.path().join("10/cmdline"), b"\xff\xfe\0claude\0").expect("bad argv0");
    write_pkexec(
        tmp.path(),
        11,
        1000,
        10,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        200,
    );
    assert_eq!(
        detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu")
        ),
        None
    );

    // Non-UTF-8 slot inside pkexec cmdline must fail closed without shifting indices.
    let bad_pkexec = tempfile::tempdir().expect("tempdir");
    write_user_proc(
        bad_pkexec.path(),
        20,
        "claude",
        1,
        &["claude"],
        &["CLAUDECODE=1"],
    );
    write_pkexec(bad_pkexec.path(), 21, 1000, 20, &["pkexec"], 300);
    for cmd in [
        b"pkexec\0\xff\0/usr/bin/pacman\0-Syu\0".as_slice(),
        b"pkexec\0--user\0\xff\0/usr/bin/pacman\0-Syu\0".as_slice(),
        b"pkexec\0/usr/bin/pacman\0\xff\0".as_slice(),
    ] {
        fs::write(bad_pkexec.path().join("21/cmdline"), cmd).expect("bad pkexec cmdline");
        assert_eq!(
            detect_pkexec_requester_in(
                bad_pkexec.path(),
                1000,
                Some("/usr/bin/pacman"),
                Some("/usr/bin/pacman -Syu")
            ),
            None
        );
    }

    // Bare pkexec /usr/bin/visudo must not steal attribution from visudo -f ...
    let strict = tempfile::tempdir().expect("tempdir");
    write_user_proc(
        strict.path(),
        30,
        "claude",
        1,
        &["claude"],
        &["CLAUDECODE=1"],
    );
    write_pkexec(
        strict.path(),
        31,
        1000,
        30,
        &["pkexec", "/usr/bin/visudo"],
        400,
    );
    assert_eq!(
        detect_pkexec_requester_in(
            strict.path(),
            1000,
            Some("/usr/bin/visudo"),
            Some("/usr/bin/visudo -f /etc/sudoers.d/foo")
        ),
        None
    );
    assert!(
        detect_pkexec_requester_in(
            strict.path(),
            1000,
            Some("/usr/bin/visudo"),
            Some("/usr/bin/visudo")
        )
        .is_some()
    );
    assert!(
        detect_pkexec_requester_in(strict.path(), 1000, Some("/usr/bin/visudo"), None).is_some()
    );

    // Exited states Z/X/x are skipped, and parent starttime > child starttime stops walk.
    let states = tempfile::tempdir().expect("tempdir");
    write_user_proc(states.path(), 40, "claude", 1, &["claude"], &[]);
    for state in ['Z', 'X', 'x'] {
        write_pkexec(
            states.path(),
            41,
            1000,
            40,
            &["pkexec", "/usr/bin/pacman", "-Syu"],
            500,
        );
        let pad = vec!["0"; 18].join(" ");
        fs::write(
            states.path().join("41/stat"),
            format!("41 (pkexec) {state} {pad} 500\n"),
        )
        .expect("zombie stat");
        assert_eq!(
            detect_pkexec_requester_in(
                states.path(),
                1000,
                Some("/usr/bin/pacman"),
                Some("/usr/bin/pacman -Syu")
            ),
            None
        );
    }
    write_pkexec(
        states.path(),
        41,
        1000,
        40,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        300,
    );
    assert_eq!(
        detect_pkexec_requester_in(
            states.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu")
        ),
        None
    );

    // Newer starttime with a lower PID beats older starttime with a higher PID.
    let ordering = tempfile::tempdir().expect("tempdir");
    write_user_proc(
        ordering.path(),
        5,
        "bash",
        1,
        &["bash"],
        &["ANTIGRAVITY_AGENT=1"],
    );
    write_pkexec(
        ordering.path(),
        6,
        1000,
        5,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        900,
    );
    write_user_proc(ordering.path(), 50, "bash", 1, &["bash"], &["OPENCODE=1"]);
    write_pkexec(
        ordering.path(),
        99,
        1000,
        50,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        600,
    );
    let newest = detect_pkexec_requester_in(
        ordering.path(),
        1000,
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
    )
    .expect("newest starttime");
    assert_eq!(newest.id, "antigravity");
}

#[test]
fn attribution_drops_truncated_trailing_environ_entry() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_user_proc(tmp.path(), 10, "bash", 1, &["bash"], &[]);
    let suffix = b"CLAUDECODE=1";
    let mut env = vec![b'A'; 256 * 1024 - suffix.len() - 1];
    env.push(0);
    env.extend_from_slice(suffix);
    assert_eq!(env.len(), 256 * 1024);
    fs::write(tmp.path().join("10/environ"), &env).expect("truncated environ");
    write_pkexec(
        tmp.path(),
        11,
        1000,
        10,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        200,
    );
    assert_eq!(
        detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu")
        ),
        None
    );

    let mut complete_env = vec![b'A'; 256 * 1024 - suffix.len() - 2];
    complete_env.push(0);
    complete_env.extend_from_slice(suffix);
    complete_env.push(0);
    assert_eq!(complete_env.len(), 256 * 1024);
    fs::write(tmp.path().join("10/environ"), &complete_env).expect("complete environ");
    let found = detect_pkexec_requester_in(
        tmp.path(),
        1000,
        Some("/usr/bin/pacman"),
        Some("/usr/bin/pacman -Syu"),
    )
    .expect("complete trailing entry");
    assert_eq!(found.id, "claude-code");
}

#[test]
fn attribution_fails_closed_when_parent_stat_is_missing_or_malformed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_user_proc(tmp.path(), 10, "claude", 1, &["claude"], &["CLAUDECODE=1"]);
    write_pkexec(
        tmp.path(),
        11,
        1000,
        10,
        &["pkexec", "/usr/bin/pacman", "-Syu"],
        200,
    );

    fs::write(tmp.path().join("10/stat"), "10 (claude) malformed").expect("bad parent stat");
    assert_eq!(
        detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu"),
        ),
        None
    );

    fs::remove_file(tmp.path().join("10/stat")).expect("remove parent stat");
    assert_eq!(
        detect_pkexec_requester_in(
            tmp.path(),
            1000,
            Some("/usr/bin/pacman"),
            Some("/usr/bin/pacman -Syu"),
        ),
        None
    );
}
