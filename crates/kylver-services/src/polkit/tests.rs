// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::*;

fn write_executable_script(dir: &tempfile::TempDir, name: &str, body: &str) -> PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, body).expect("write mock script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

#[test]
fn parses_helper_line_protocol_and_passwd_entries() {
    for (line, expected) in [
        (
            "PAM_PROMPT_ECHO_OFF Password: \n",
            HelperLine::PamPromptEchoOff("Password:".to_owned()),
        ),
        (
            "PAM_PROMPT_ECHO_ON Verification code:",
            HelperLine::PamPromptEchoOn("Verification code:".to_owned()),
        ),
        (
            "PAM_ERROR_MSG Incorrect password",
            HelperLine::PamErrorMsg("Incorrect password".to_owned()),
        ),
        (
            "PAM_TEXT_INFO Touch sensor",
            HelperLine::PamTextInfo("Touch sensor".to_owned()),
        ),
        ("PAM_TEXT_INFO", HelperLine::PamTextInfo(String::new())),
        (
            "PAM_PROMPT_ECHO_OFF_BOGUS foo",
            HelperLine::Unknown("PAM_PROMPT_ECHO_OFF_BOGUS foo".to_owned()),
        ),
        (
            "PAM_PROMPT_ECHO_ON_BOGUS foo",
            HelperLine::Unknown("PAM_PROMPT_ECHO_ON_BOGUS foo".to_owned()),
        ),
        (
            "PAM_ERROR_MSG_BOGUS bar",
            HelperLine::Unknown("PAM_ERROR_MSG_BOGUS bar".to_owned()),
        ),
        (
            "PAM_TEXT_INFO_BOGUS baz",
            HelperLine::Unknown("PAM_TEXT_INFO_BOGUS baz".to_owned()),
        ),
        ("SUCCESS\n", HelperLine::Success),
        ("FAILURE\r\n", HelperLine::Failure),
        (
            "SOMETHING_ELSE\n",
            HelperLine::Unknown("SOMETHING_ELSE".to_owned()),
        ),
    ] {
        assert_eq!(parse_helper_line(line), expected);
    }

    let passwd = "+\nmalformed_nis_entry\nroot:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:/bin/zsh\n";
    assert_eq!(
        parse_username_from_passwd(passwd, 1000).as_deref(),
        Some("alice")
    );
    assert_eq!(parse_username_from_passwd(passwd, 9999), None);
}

#[test]
fn zeroizes_secret_bytes_buffer_and_redacts_debug() {
    let mut secret = SecretBytes::from_string("top-secret-passphrase".to_owned());
    assert_eq!(secret.as_bytes(), b"top-secret-passphrase");
    let dbg = format!("{secret:?}");
    assert!(!dbg.contains("top-secret-passphrase"));
    assert!(dbg.contains("REDACTED"));
    secret.zeroize_now();
    assert!(secret.as_bytes().is_empty());
}

#[test]
fn resolves_multi_distro_helper_paths_and_validates_env_override() {
    let dir = tempfile::tempdir().expect("tempdir");
    let arch = dir.path().join("usr/lib/polkit-1/polkit-agent-helper-1");
    let fedora = dir.path().join("usr/libexec/polkit-agent-helper-1");
    let deb_x64 = dir
        .path()
        .join("usr/lib/x86_64-linux-gnu/polkit-1/polkit-agent-helper-1");
    let deb_arm = dir
        .path()
        .join("usr/lib/aarch64-linux-gnu/polkit-1/polkit-agent-helper-1");
    let candidates: Vec<&Path> = vec![&arch, &fedora, &deb_x64, &deb_arm];

    // When no candidate exists and no env override is set, fall back to default constant.
    assert_eq!(
        resolve_polkit_helper_path_with(None, &candidates),
        PathBuf::from(DEFAULT_POLKIT_HELPER_PATH)
    );

    // Create Debian aarch64 candidate first -> resolves to aarch64.
    fs::create_dir_all(deb_arm.parent().expect("parent")).expect("mkdir");
    fs::write(&deb_arm, "#!/bin/sh\n").expect("write");
    assert_eq!(resolve_polkit_helper_path_with(None, &candidates), deb_arm);

    // Create Debian x86_64 -> higher priority than aarch64.
    fs::create_dir_all(deb_x64.parent().expect("parent")).expect("mkdir");
    fs::write(&deb_x64, "#!/bin/sh\n").expect("write");
    assert_eq!(resolve_polkit_helper_path_with(None, &candidates), deb_x64);

    // Create Fedora /usr/libexec -> higher priority than Debian multiarch.
    fs::create_dir_all(fedora.parent().expect("parent")).expect("mkdir");
    fs::write(&fedora, "#!/bin/sh\n").expect("write");
    assert_eq!(resolve_polkit_helper_path_with(None, &candidates), fedora);

    // Create Arch /usr/lib/polkit-1 -> highest candidate priority.
    fs::create_dir_all(arch.parent().expect("parent")).expect("mkdir");
    fs::write(&arch, "#!/bin/sh\n").expect("write");
    assert_eq!(resolve_polkit_helper_path_with(None, &candidates), arch);

    // Valid absolute KYLVER_POLKIT_HELPER override beats all candidates.
    assert_eq!(
        resolve_polkit_helper_path_with(Some("/nix/store/abc/polkit-agent-helper-1"), &candidates),
        PathBuf::from("/nix/store/abc/polkit-agent-helper-1")
    );

    // Invalid env overrides (empty, relative, traversal, dot/empty segments, control chars)
    // are ignored.
    for bad in [
        "",
        "   ",
        "relative/polkit-agent-helper-1",
        "/usr/lib/../bin/helper",
        "/usr/./bin/helper",
        "/usr//bin/helper",
        "/usr/bin/helper/",
        "/usr/lib/helper\n",
        "/usr/lib/helper\0",
        "/",
    ] {
        assert_eq!(
            resolve_polkit_helper_path_with(Some(bad), &candidates),
            arch,
            "expected invalid env override {bad:?} to be ignored"
        );
    }
}

fn process_agent(polkit_helper_program: PathBuf, udisksctl_program: PathBuf) -> PolkitAgent {
    PolkitAgent::offline_with_helpers(PolkitHelperConfig {
        polkit_helper_program,
        polkit_helper_socket: None,
        udisksctl_program,
    })
}

fn retry_agent(dir: &tempfile::TempDir) -> PolkitAgent {
    let helper = write_executable_script(
        dir,
        "mock-polkit-helper.sh",
        r#"#!/bin/sh
IFS= read -r cookie
echo "PAM_PROMPT_ECHO_OFF Password:"
IFS= read -r password
if [ "$cookie" = "cookie-1" ] && [ "$password" = "correct-horse" ]; then
  echo "SUCCESS"
  exit 0
else
  echo "PAM_ERROR_MSG Wrong password"
  echo "FAILURE"
  exit 1
fi
"#,
    );

    process_agent(helper, PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM))
}

fn assert_prompt_priority(
    agent: &PolkitAgent,
    details: &BTreeMap<String, String>,
    drive_cookie: &str,
) {
    let snap = agent.snapshot();
    assert_eq!(snap.queue.len(), 3);
    assert_eq!(snap.queue[0].cookie, "cookie-1");
    assert_eq!(&snap.queue[0].details, details);
    let queued = &snap.queue[1..];
    assert_eq!(queued[0].cookie, "cookie-2");
    assert_eq!(queued[1].cookie, drive_cookie);
    assert_eq!(
        snap.active.as_ref().map(|p| p.cookie.as_str()),
        Some("cookie-1")
    );
}

fn assert_retry_succeeds(
    agent: &PolkitAgent,
    rt: &tokio::runtime::Runtime,
    reply1: oneshot::Receiver<Result<(), PolkitDbusError>>,
) {
    // Wrong password returns Failure and retains prompt in Error state for retry.
    let wrong = rt
        .block_on(agent.submit("cookie-1", "alice", "wrong-pass".to_owned()))
        .expect("submit wrong");
    assert_eq!(wrong, SubmitOutcome::Failed("Wrong password".to_owned()));
    assert_eq!(
        agent.snapshot().active.as_ref().map(|p| &p.status),
        Some(&PolkitPromptStatus::Error("Wrong password".to_owned()))
    );

    // Retry with correct password succeeds and resolves BeginAuthentication reply.
    let right = rt
        .block_on(agent.submit("cookie-1", "alice", "correct-horse".to_owned()))
        .expect("submit right");
    assert_eq!(right, SubmitOutcome::Succeeded);
    assert!(rt.block_on(reply1).expect("reply1 channel").is_ok());
    assert_eq!(agent.snapshot().queue.len(), 2);
}

#[test]
fn handles_polkit_retry_success_details_priority_and_cancellation_offline() {
    let dir = tempfile::tempdir().expect("tempdir");
    let agent = retry_agent(&dir);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");

    // Enqueue a DriveUnlock prompt first to verify Polkit prompts jump ahead in priority.
    let drive_cookie = agent
        .unlock_drive("/dev/nvme0n1p4", "Vault")
        .expect("drive unlock");

    let mut details = BTreeMap::new();
    details.insert("program".to_owned(), "/usr/bin/pacman".to_owned());
    details.insert("command_line".to_owned(), "/usr/bin/pacman -Syu".to_owned());

    let reply1 = agent.enqueue_test_prompt_with_details(
        "cookie-1",
        "org.freedesktop.policykit.exec",
        "Authentication is required to run /usr/bin/pacman",
        "security-high",
        details.clone(),
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );
    let reply2 = agent.enqueue_test_prompt(
        "cookie-2",
        "org.freedesktop.policykit.exec",
        "Second queued prompt",
        "security-high",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(0),
            username: "root".to_owned(),
        }],
    );

    assert_prompt_priority(&agent, &details, &drive_cookie);
    assert_retry_succeeds(&agent, &rt, reply1);

    // Cancelling cookie-2 removes it and resolves BeginAuthentication with Cancelled error.
    assert!(agent.cancel("cookie-2"));
    let cancel_res = rt.block_on(reply2).expect("reply2 channel");
    assert!(matches!(cancel_res, Err(PolkitDbusError::Cancelled(_))));
    assert_eq!(agent.snapshot().queue.len(), 1);
    assert_eq!(
        agent.snapshot().active.as_ref().map(|p| p.cookie.as_str()),
        Some(drive_cookie.as_str())
    );
}

#[test]
fn cancels_in_flight_helper_process_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let helper = write_executable_script(
        &dir,
        "slow-polkit-helper.sh",
        "#!/bin/sh\nIFS= read -r _cookie\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _pw\nexec sleep 30\n",
    );

    let agent = Arc::new(process_agent(
        helper,
        PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
    ));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");

    let reply_rx = agent.enqueue_test_prompt(
        "slow-cookie",
        "org.freedesktop.policykit.exec",
        "Slow auth",
        "",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );

    let outcome = rt.block_on(async {
        let a1 = Arc::clone(&agent);
        let submit_fut =
            tokio::spawn(async move { a1.submit("slow-cookie", "alice", "pw".to_owned()).await });
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        assert!(agent.cancel("slow-cookie"));
        submit_fut.await.expect("join submit").expect("submit ok")
    });

    assert_eq!(outcome, SubmitOutcome::Cancelled);
    assert!(matches!(
        rt.block_on(reply_rx).expect("reply"),
        Err(PolkitDbusError::Cancelled(_))
    ));
}

fn recording_udisks(dir: &tempfile::TempDir, argv_dump: &Path, stdin_dump: &Path) -> PathBuf {
    write_executable_script(
        dir,
        "mock-udisksctl.sh",
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > '{}'
cat > '{}'
pw=$(cat '{}')
if [ "$pw" = "luks-secret-123" ]; then
  exit 0
else
  echo "Error unlocking: Incorrect passphrase" >&2
  exit 1
fi
"#,
            argv_dump.display(),
            stdin_dump.display(),
            stdin_dump.display()
        ),
    )
}

#[test]
fn unlock_drive_passes_passphrase_strictly_over_stdin_never_argv() {
    let dir = tempfile::tempdir().expect("tempdir");
    let argv_dump = dir.path().join("argv.txt");
    let stdin_dump = dir.path().join("stdin.txt");
    let mock_udisks = recording_udisks(&dir, &argv_dump, &stdin_dump);
    let agent = process_agent(PathBuf::from(DEFAULT_POLKIT_HELPER_PATH), mock_udisks);

    let cookie = agent
        .unlock_drive("/dev/nvme0n1p3", "Backup SSD · 1T")
        .expect("valid device");
    assert_eq!(
        agent
            .snapshot()
            .active
            .as_ref()
            .map(|p| p.action_id.as_str()),
        Some(DRIVE_UNLOCK_ACTION_ID)
    );
    // Duplicate queue for same device deduplicates cleanly.
    assert_eq!(
        agent
            .unlock_drive("/dev/nvme0n1p3", "Backup SSD · 1T")
            .expect("dedup device"),
        cookie
    );
    assert_eq!(agent.snapshot().queue.len(), 1);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");

    // Wrong passphrase -> stays queued with Error for retry.
    let fail = rt
        .block_on(agent.submit(&cookie, "", "bad-pass".to_owned()))
        .expect("submit bad");
    assert!(matches!(fail, SubmitOutcome::Failed(_)));
    assert_eq!(agent.snapshot().queue.len(), 1);

    // Correct passphrase -> succeeds and never appears in argv!
    let ok = rt
        .block_on(agent.submit(&cookie, "", "luks-secret-123".to_owned()))
        .expect("submit good");
    assert_eq!(ok, SubmitOutcome::Succeeded);
    assert!(agent.snapshot().queue.is_empty());

    let argv_text = fs::read_to_string(&argv_dump).expect("read argv");
    assert!(!argv_text.contains("luks-secret-123"));
    for arg in [
        "unlock",
        "--block-device=/dev/nvme0n1p3",
        "--key-file",
        "/dev/stdin",
    ] {
        assert!(argv_text.contains(arg));
    }

    let stdin_text = fs::read_to_string(&stdin_dump).expect("read stdin");
    assert_eq!(stdin_text, "luks-secret-123");
}

#[test]
fn rejects_invalid_and_flag_like_block_device_paths() {
    let agent = PolkitAgent::offline();
    for bad in [
        "",
        "-b",
        "--read-only",
        "/tmp/fake-dev",
        "/dev/",
        "/dev/.",
        "/dev//",
        "/dev/./sda",
        "/dev/sda/",
        "/dev/../etc/passwd",
        "/dev/sda 1",
        "/dev/sda\n",
        "/dev/sda\0",
        "/dev/sda;rm",
    ] {
        assert!(
            validate_block_device_path(bad).is_err(),
            "expected validate_block_device_path to reject {bad:?}"
        );
        assert!(
            matches!(
                agent.unlock_drive(bad, "Bad Drive"),
                Err(ServiceError::InvalidArgs(_))
            ),
            "expected unlock_drive to reject {bad:?}"
        );
    }
    assert!(validate_block_device_path("/dev/mapper/luks-1").is_ok());
    assert!(validate_block_device_path("/dev/nvme0n1p3").is_ok());
}

#[test]
fn cancel_all_notifies_subscribers_when_prompts_are_cleared() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let agent = PolkitAgent::offline();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    agent.subscribe(move |_| {
        hits_cb.fetch_add(1, Ordering::AcqRel);
    });

    // Empty cancel_all is a no-op and does not fire notifications.
    agent.cancel_all();
    assert_eq!(hits.load(Ordering::Acquire), 0);

    let mut rx = agent.enqueue_test_prompt(
        "cancel-all-cookie",
        "org.freedesktop.policykit.exec",
        "Authenticate",
        "security-high",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );
    assert_eq!(hits.load(Ordering::Acquire), 1);

    agent.cancel_all();
    assert_eq!(hits.load(Ordering::Acquire), 2);
    assert!(agent.snapshot().queue.is_empty());
    assert!(matches!(
        rx.try_recv().expect("cancel_all reply"),
        Err(PolkitDbusError::Cancelled(_))
    ));
}

fn assert_nonzero_exit_fails(dir: &tempfile::TempDir, rt: &tokio::runtime::Runtime) {
    // 2. Helper that prints SUCCESS but exits non-zero MUST fail!
    let success_exit1 = write_executable_script(
        dir,
        "success-exit1.sh",
        "#!/bin/sh\nIFS= read -r _c\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _p\necho SUCCESS\nexit 1\n",
    );
    let agent2 = process_agent(success_exit1, PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM));
    let _rx2 = agent2.enqueue_test_prompt(
        "c2",
        "org.freedesktop.policykit.exec",
        "Auth",
        "",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );
    let res2 = rt
        .block_on(agent2.submit("c2", "alice", "pw".to_owned()))
        .expect("submit");
    assert!(
        matches!(res2, SubmitOutcome::Failed(_)),
        "SUCCESS with exit 1 must NOT succeed"
    );
}

fn assert_overlapping_cancellation(dir: &tempfile::TempDir, rt: &tokio::runtime::Runtime) {
    // 3. Overlapping submits: cancelled attempt 1 must NOT remove attempt 2's cancel handle!
    let slow_helper = write_executable_script(
        dir,
        "slow-overlap.sh",
        "#!/bin/sh\nIFS= read -r _c\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _p\nexec sleep 30\n",
    );
    let agent3 = Arc::new(process_agent(
        slow_helper,
        PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
    ));
    let _rx3 = agent3.enqueue_test_prompt(
        "c3",
        "org.freedesktop.policykit.exec",
        "Overlap",
        "",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );

    let (out1, out2) = rt.block_on(async {
        let a1 = Arc::clone(&agent3);
        let t1 = tokio::spawn(async move { a1.submit("c3", "alice", "pw1".to_owned()).await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let a2 = Arc::clone(&agent3);
        let t2 = tokio::spawn(async move { a2.submit("c3", "alice", "pw2".to_owned()).await });
        // Wait for attempt 1 to finish cancelling and attempt 2 to be running.
        let out1 = t1.await.expect("join t1").expect("t1 ok");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        // Now cancel("c3") MUST still cancel attempt 2 promptly!
        assert!(agent3.cancel("c3"));
        let out2 = t2.await.expect("join t2").expect("t2 ok");
        (out1, out2)
    });
    assert_eq!(out1, SubmitOutcome::Cancelled);
    assert_eq!(out2, SubmitOutcome::Cancelled);
}

#[test]
fn validates_username_cookie_strict_success_and_attempt_tagged_cancels() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Helper that exits 0 WITHOUT printing SUCCESS MUST fail!
    let exit0_no_success = write_executable_script(
        &dir,
        "exit0-no-success.sh",
        "#!/bin/sh\nIFS= read -r _c\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _p\nexit 0\n",
    );
    let agent1 = process_agent(exit0_no_success, PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM));
    let _rx1 = agent1.enqueue_test_prompt(
        "c1",
        "org.freedesktop.policykit.exec",
        "Auth",
        "",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");

    // Malformed username / unauthorized user / newline cookie rejected with InvalidArgs.
    assert!(matches!(
        rt.block_on(agent1.submit("c1\ninjected", "alice", "pw".to_owned())),
        Err(ServiceError::InvalidArgs(_))
    ));
    assert!(matches!(
        rt.block_on(agent1.submit("c1", "root", "pw".to_owned())),
        Err(ServiceError::InvalidArgs(_))
    ));
    assert!(matches!(
        rt.block_on(agent1.submit("c1", "-alice", "pw".to_owned())),
        Err(ServiceError::InvalidArgs(_))
    ));

    let res1 = rt
        .block_on(agent1.submit("c1", "alice", "pw".to_owned()))
        .expect("submit");
    assert!(
        matches!(res1, SubmitOutcome::Failed(_)),
        "exit 0 without SUCCESS must NOT succeed"
    );

    assert_nonzero_exit_fails(&dir, &rt);
    assert_overlapping_cancellation(&dir, &rt);
}

#[test]
fn duplicate_cookie_is_rejected_without_stranding_original_prompt() {
    let agent = PolkitAgent::offline();
    let id = PolkitIdentity {
        kind: "unix-user".to_owned(),
        uid: Some(1000),
        username: "alice".to_owned(),
    };
    let mut first_rx = agent.enqueue_test_prompt(
        "dup-cookie",
        "org.freedesktop.policykit.exec",
        "First",
        "",
        vec![id.clone()],
    );
    let mut dup_rx = agent.enqueue_test_prompt(
        "dup-cookie",
        "org.freedesktop.policykit.exec",
        "Duplicate",
        "",
        vec![id.clone()],
    );

    assert!(matches!(
        dup_rx.try_recv(),
        Ok(Err(PolkitDbusError::Failed(_)))
    ));
    assert_eq!(agent.snapshot().queue.len(), 1);
    assert_eq!(agent.snapshot().queue[0].message, "First");
    assert!(first_rx.try_recv().is_err());

    assert!(agent.cancel("dup-cookie"));
    assert!(matches!(
        first_rx.try_recv(),
        Ok(Err(PolkitDbusError::Cancelled(_)))
    ));
    assert!(agent.snapshot().queue.is_empty());

    let mut re_rx = agent.enqueue_test_prompt(
        "dup-cookie",
        "org.freedesktop.policykit.exec",
        "Re-enqueued",
        "",
        vec![id],
    );
    assert_eq!(agent.snapshot().queue.len(), 1);
    assert_eq!(agent.snapshot().queue[0].message, "Re-enqueued");
    assert!(re_rx.try_recv().is_err());
}

struct PrivateDbusDaemon {
    child: std::process::Child,
    address: String,
}

impl PrivateDbusDaemon {
    fn start() -> Self {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        let mut child = Command::new("dbus-daemon")
            .args([
                "--session",
                "--nofork",
                "--nopidfile",
                "--print-address=1",
                "--address=unix:tmpdir=/tmp",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn private dbus-daemon");
        let stdout = child.stdout.take().expect("dbus-daemon stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read dbus address");
        let address = line.trim().to_owned();
        assert!(!address.is_empty(), "empty dbus-daemon address");
        Self { child, address }
    }
}

impl Drop for PrivateDbusDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn call_begin_auth(
    conn: &Connection,
    agent_name: &str,
    cookie: &str,
) -> Result<(), zbus::Error> {
    let details: HashMap<String, String> = HashMap::new();
    let identities: Vec<(String, HashMap<String, OwnedValue>)> = Vec::new();
    conn.call_method(
        Some(agent_name),
        POLKIT_AGENT_PATH,
        Some(POLKIT_AGENT_INTERFACE),
        "BeginAuthentication",
        &(
            "org.example.action",
            "Auth",
            "",
            details,
            cookie,
            identities,
        ),
    )
    .await
    .map(|_| ())
}

async fn call_cancel_auth(
    conn: &Connection,
    agent_name: &str,
    cookie: &str,
) -> Result<(), zbus::Error> {
    conn.call_method(
        Some(agent_name),
        POLKIT_AGENT_PATH,
        Some(POLKIT_AGENT_INTERFACE),
        "CancelAuthentication",
        &(cookie,),
    )
    .await
    .map(|_| ())
}

#[test]
fn authentication_agent_verifies_polkit_bus_owner_not_uid_zero() {
    let daemon = PrivateDbusDaemon::start();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("rt");

    rt.block_on(async {
        let agent = PolkitAgent::offline();
        let agent_conn = zbus::connection::Builder::address(daemon.address.as_str())
            .expect("agent addr")
            .serve_at(
                POLKIT_AGENT_PATH,
                PolkitDbusInterface {
                    inner: Arc::clone(&agent.inner),
                },
            )
            .expect("serve_at")
            .build()
            .await
            .expect("agent conn");
        let agent_unique = agent_conn
            .unique_name()
            .expect("agent unique name")
            .to_string();

        let owner_conn = zbus::connection::Builder::address(daemon.address.as_str())
            .expect("owner addr")
            .build()
            .await
            .expect("owner conn");
        let impostor_conn = zbus::connection::Builder::address(daemon.address.as_str())
            .expect("impostor addr")
            .build()
            .await
            .expect("impostor conn");

        // Unowned org.freedesktop.PolicyKit1 must reject calls.
        assert!(
            call_begin_auth(&impostor_conn, &agent_unique, "c-unowned")
                .await
                .is_err()
        );
        assert!(
            call_cancel_auth(&impostor_conn, &agent_unique, "c-unowned")
                .await
                .is_err()
        );
        assert!(agent.snapshot().queue.is_empty());

        // Claim org.freedesktop.PolicyKit1 on owner_conn (same non-root UID).
        owner_conn
            .request_name(POLKIT_BUS_NAME)
            .await
            .expect("claim polkit bus name");

        // Same-UID non-owner must be rejected on both methods.
        let mut seeded_rx =
            agent.enqueue_test_prompt("c-seeded", "org.example.action", "Seeded", "", Vec::new());
        assert!(
            call_begin_auth(&impostor_conn, &agent_unique, "c-impostor")
                .await
                .is_err()
        );
        assert!(
            call_cancel_auth(&impostor_conn, &agent_unique, "c-seeded")
                .await
                .is_err()
        );
        assert_eq!(agent.snapshot().queue.len(), 1);
        assert!(seeded_rx.try_recv().is_err());

        // Current owner succeeds on CancelAuthentication and BeginAuthentication.
        call_cancel_auth(&owner_conn, &agent_unique, "c-seeded")
            .await
            .expect("owner cancel succeeds");
        assert!(matches!(
            seeded_rx.try_recv(),
            Ok(Err(PolkitDbusError::Cancelled(_)))
        ));
        assert!(agent.snapshot().queue.is_empty());

        let owner_for_begin = owner_conn.clone();
        let target_for_begin = agent_unique.clone();
        let begin_task = tokio::spawn(async move {
            call_begin_auth(&owner_for_begin, &target_for_begin, "c-owner").await
        });
        let mut queued = false;
        for _ in 0..50 {
            if agent.snapshot().queue.iter().any(|p| p.cookie == "c-owner") {
                queued = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(queued, "owner BeginAuthentication must enqueue prompt");
        assert!(agent.cancel("c-owner"));
        let begin_err = begin_task
            .await
            .expect("join begin task")
            .expect_err("cancelled auth returns error");
        assert!(
            begin_err.to_string().contains("Cancelled"),
            "expected Cancelled error, got: {begin_err}"
        );
    });
}

struct WarnCapture {
    messages: Arc<Mutex<Vec<(String, String)>>>,
}

impl tracing::Subscriber for WarnCapture {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.level() <= &tracing::Level::WARN
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct MsgVisitor(String);
        impl tracing::field::Visit for MsgVisitor {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut visitor = MsgVisitor(String::new());
        event.record(&mut visitor);
        self.messages
            .lock()
            .expect("lock messages")
            .push((event.metadata().target().to_owned(), visitor.0));
    }

    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn unauthorized_polkit_caller_emits_tracing_warn() {
    let daemon = PrivateDbusDaemon::start();
    let messages = Arc::new(Mutex::new(Vec::new()));
    let subscriber = WarnCapture {
        messages: Arc::clone(&messages),
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");

    rt.block_on(async {
        let _guard = tracing::subscriber::set_default(subscriber);
        let agent = PolkitAgent::offline();
        let agent_conn = zbus::connection::Builder::address(daemon.address.as_str())
            .expect("agent addr")
            .serve_at(
                POLKIT_AGENT_PATH,
                PolkitDbusInterface {
                    inner: Arc::clone(&agent.inner),
                },
            )
            .expect("serve_at")
            .build()
            .await
            .expect("agent conn");
        let agent_unique = agent_conn.unique_name().expect("unique").to_string();
        let owner_conn = zbus::connection::Builder::address(daemon.address.as_str())
            .expect("owner addr")
            .build()
            .await
            .expect("owner conn");
        let impostor_conn = zbus::connection::Builder::address(daemon.address.as_str())
            .expect("impostor addr")
            .build()
            .await
            .expect("impostor conn");

        assert!(
            call_begin_auth(&impostor_conn, &agent_unique, "c-warn-unowned")
                .await
                .is_err()
        );
        owner_conn
            .request_name(POLKIT_BUS_NAME)
            .await
            .expect("claim");
        assert!(
            call_cancel_auth(&impostor_conn, &agent_unique, "c-warn-mismatch")
                .await
                .is_err()
        );
    });

    let logged = messages.lock().expect("lock messages");
    assert!(
        logged
            .iter()
            .any(|(t, m)| t == "kylver_services::polkit" && m.contains("failed to resolve")),
        "expected unowned PolicyKit1 warn log, got {logged:?}"
    );
    assert!(
        logged
            .iter()
            .any(|(t, m)| t == "kylver_services::polkit" && m.contains("unauthorized")),
        "expected unauthorized caller warn log, got {logged:?}"
    );
}

#[test]
fn process_helper_keeps_stdin_open_for_multistep_and_restart_guards_front() {
    let dir = tempfile::tempdir().expect("tempdir");
    let helper = write_executable_script(
        &dir,
        "multistep-helper.sh",
        r#"#!/bin/sh
IFS= read -r _cookie
echo "PAM_PROMPT_ECHO_OFF Password:"
IFS= read -r pw
if [ "$pw" != "step1" ]; then
  echo "PAM_ERROR_MSG Bad password"
  echo "FAILURE"
  exit 1
fi
echo "PAM_PROMPT_ECHO_ON OTP:"
IFS= read -r otp
if [ "$otp" = "654321" ]; then
  echo "SUCCESS"
  exit 0
fi
echo "PAM_ERROR_MSG Bad OTP"
echo "FAILURE"
exit 1
"#,
    );
    let agent = process_agent(helper, PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM));
    let drive_cookie = agent.unlock_drive("/dev/nvme0n1p9", "Data").expect("drive");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");

    rt.block_on(async {
        assert!(!agent.restart_session(&drive_cookie));
        assert!(!agent.restart_session("missing"));
        let r1 = agent.enqueue_test_prompt(
            "proc-1",
            "org.freedesktop.policykit.exec",
            "First",
            "",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        let _r2 = agent.enqueue_test_prompt(
            "proc-2",
            "org.freedesktop.policykit.exec",
            "Second",
            "",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        assert!(!agent.restart_session("proc-2"));

        let next = agent
            .submit("proc-1", "alice", "step1".to_owned())
            .await
            .expect("submit step1");
        assert_eq!(
            next,
            SubmitOutcome::NeedsInput {
                prompt_text: "OTP:".to_owned(),
                echo_on: true,
                info_message: None,
                error_message: None,
            }
        );
        let done = agent
            .submit("proc-1", "alice", "654321".to_owned())
            .await
            .expect("submit otp");
        assert_eq!(done, SubmitOutcome::Succeeded);
        assert!(r1.await.expect("r1").is_ok());
    });
}

#[test]
fn queued_response_is_not_sent_to_echo_on_or_closed_waiter() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");

    rt.block_on(async {
        let (mut server_end, client_end) = tokio::io::duplex(256);
        let (read_half, write_half) = tokio::io::split(client_end);
        let (reply_tx, reply_rx) = oneshot::channel();
        let (_resp_tx, resp_rx) = tokio::sync::mpsc::channel(2);
        let (_cancel_tx, mut cancel_rx) = oneshot::channel();
        let mut seen_prompt = None;

        tokio::io::AsyncWriteExt::write_all(
            &mut server_end,
            b"PAM_PROMPT_ECHO_ON Verification code: \nFAILURE\n",
        )
        .await
        .expect("write echo-on");
        drop(server_end);

        let res = helpers::converse_with_helper(
            read_half,
            Some(write_half),
            Some(helpers::SessionResponse {
                secret: SecretBytes::from_string("super-secret".to_owned()),
                reply_tx,
            }),
            resp_rx,
            &mut cancel_rx,
            |u| {
                if let helpers::SessionUpdate::Prompt { echo_on, .. } = u {
                    seen_prompt = Some(echo_on);
                }
            },
        )
        .await;
        assert_eq!(seen_prompt, Some(true));
        assert_eq!(
            reply_rx.await.expect("waiter").expect("ok"),
            SubmitOutcome::NeedsInput {
                prompt_text: "Verification code:".to_owned(),
                echo_on: true,
                info_message: None,
                error_message: None,
            }
        );
        assert!(res.waiters.is_empty());

        let (mut server_end2, client_end2) = tokio::io::duplex(256);
        let (read_half2, write_half2) = tokio::io::split(client_end2);
        let (dead_tx, dead_rx) = oneshot::channel();
        drop(dead_rx);
        let (_resp_tx2, resp_rx2) = tokio::sync::mpsc::channel(2);
        let (_cancel_tx2, mut cancel_rx2) = oneshot::channel();
        let mut got_submitting = false;
        let mut got_prompt = false;

        let reader_task = tokio::spawn(async move {
            tokio::io::AsyncWriteExt::write_all(
                &mut server_end2,
                b"PAM_PROMPT_ECHO_OFF Password: \n",
            )
            .await
            .expect("write echo-off");
            tokio::io::AsyncWriteExt::shutdown(&mut server_end2)
                .await
                .expect("shutdown write half");
            let mut buf = Vec::new();
            tokio::io::AsyncReadExt::read_to_end(&mut server_end2, &mut buf)
                .await
                .expect("read server");
            buf
        });

        let _ = helpers::converse_with_helper(
            read_half2,
            Some(write_half2),
            Some(helpers::SessionResponse {
                secret: SecretBytes::from_string("never-send".to_owned()),
                reply_tx: dead_tx,
            }),
            resp_rx2,
            &mut cancel_rx2,
            |u| match u {
                helpers::SessionUpdate::Submitting => got_submitting = true,
                helpers::SessionUpdate::Prompt { echo_on: false, .. } => got_prompt = true,
                _ => {}
            },
        )
        .await;
        let received = reader_task.await.expect("join reader");
        assert!(
            received.is_empty(),
            "secret must not be written to closed waiter: {received:?}"
        );
        assert!(!got_submitting);
        assert!(got_prompt);
    });
}

#[test]
fn identity_switch_resets_attempt_and_stale_success_cannot_complete_prompt() {
    let agent = Arc::new(PolkitAgent::offline());
    let ids = vec![
        PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        },
        PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(0),
            username: "root".to_owned(),
        },
    ];
    let mut reply_rx = agent.enqueue_test_prompt("c-stale", "org.example", "Auth", "", ids);
    {
        let mut st = agent.inner.state.write().expect("state");
        st.prompts[0].attempt_id = 77;
        st.prompts[0].prompt.info_message = Some("old info".to_owned());
    }
    assert!(agent.select_identity("c-stale", "root"));
    {
        let st = agent.inner.state.read().expect("state");
        assert_eq!(st.prompts[0].attempt_id, 0);
        assert_eq!(st.prompts[0].prompt.info_message, None);
    }

    let stale_out = agent
        .inner
        .finish_session("c-stale", 0, &Ok(SubmitOutcome::Succeeded))
        .expect("finish stale");
    assert_eq!(stale_out, SubmitOutcome::Cancelled);
    assert_eq!(agent.snapshot().queue.len(), 1);
    assert!(reply_rx.try_recv().is_err());

    {
        let mut st = agent.inner.state.write().expect("state");
        st.prompts[0].attempt_id = 88;
        st.prompts[0].prompt.info_message = Some("stale".to_owned());
    }
    assert!(
        agent
            .inner
            .sync_selected_identity_for_submit("c-stale", "alice")
    );
    let snap = agent.snapshot();
    assert_eq!(snap.queue[0].selected_identity, "alice");
    assert_eq!(snap.queue[0].info_message, None);
}

#[test]
fn restart_session_refuses_waiting_reply_and_drop_guard_cancels_submit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let helper = write_executable_script(
        &dir,
        "hang-after-pw.sh",
        "#!/bin/sh\nIFS= read -r _c\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _p\nexec sleep 30\n",
    );
    let agent = Arc::new(process_agent(
        helper,
        PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
    ));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let _rx = agent.enqueue_test_prompt(
        "c-drop",
        "org.freedesktop.policykit.exec",
        "Auth",
        "",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );

    rt.block_on(async {
        let a2 = Arc::clone(&agent);
        let check = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            a2.restart_session("c-drop")
        });
        let timed = tokio::time::timeout(
            std::time::Duration::from_millis(80),
            agent.submit("c-drop", "alice", "pw".to_owned()),
        )
        .await;
        assert!(timed.is_err(), "submit should time out and drop");
        assert!(
            !check.await.expect("join check"),
            "restart_session must not clobber active WaitingReply session"
        );
        assert!(
            agent
                .inner
                .active_sessions
                .lock()
                .expect("sessions")
                .is_empty(),
            "drop guard must remove cancelled attempt"
        );
        let snap = agent.snapshot();
        assert!(!snap.queue[0].session_active);
        assert_eq!(snap.queue[0].status, PolkitPromptStatus::AwaitingInput);
    });
}

#[test]
fn helper_exit_grace_kills_lingering_process_and_rejects_oversized_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let linger = write_executable_script(
        &dir,
        "linger.sh",
        "#!/bin/sh\nIFS= read -r _c\necho SUCCESS\nexec sleep 30\n",
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    rt.block_on(async {
        let (_resp_tx, resp_rx) = tokio::sync::mpsc::channel(1);
        let (_cancel_tx, mut cancel_rx) = oneshot::channel();
        let started = std::time::Instant::now();
        let res = helpers::run_polkit_helper_process_with_grace(
            &linger,
            &helpers::HelperRequest {
                cookie: "c-linger".to_owned(),
                username: "alice".to_owned(),
            },
            None,
            resp_rx,
            &mut cancel_rx,
            std::time::Duration::from_millis(80),
            |_| {},
        )
        .await;
        assert!(matches!(res.outcome, Ok(SubmitOutcome::Failed(_))));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));

        let (mut server_end, client_end) = tokio::io::duplex(32 * 1024);
        let (read_half, write_half) = tokio::io::split(client_end);
        let writer = tokio::spawn(async move {
            let giant = vec![b'A'; 16 * 1024 + 32];
            let _ = tokio::io::AsyncWriteExt::write_all(&mut server_end, &giant).await;
        });
        let (_rtx, rrx) = tokio::sync::mpsc::channel(1);
        let (_ctx, mut crx) = oneshot::channel();
        let res =
            helpers::converse_with_helper(read_half, Some(write_half), None, rrx, &mut crx, |_| {})
                .await;
        writer.abort();
        assert!(matches!(
            res.outcome,
            Err(ServiceError::Io(ref err)) if err.kind() == std::io::ErrorKind::InvalidData
        ));
    });
}

#[test]
fn prompted_failure_clears_info_message_and_empty_identities_skip_autostart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("no-autostart.socket");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let agent = PolkitAgent::offline_with_helpers(PolkitHelperConfig {
        polkit_helper_program: PathBuf::from("/nonexistent/helper"),
        polkit_helper_socket: Some(sock_path.clone()),
        udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
    });

    rt.block_on(async {
        let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind");
        agent.attach_runtime(&tokio::runtime::Handle::current());
        let mut no_uid_details = HashMap::new();
        no_uid_details.insert("uid".to_owned(), OwnedValue::from(-1i32));
        let parsed = parse_polkit_identities(&[("unix-user".to_owned(), no_uid_details)]);
        assert_eq!(parsed[0].username, "");
        assert_eq!(select_default_identity(&[]), "");

        let _r_empty = agent.enqueue_test_prompt("empty-ids", "org.example", "Auth", "", vec![]);
        assert!(!agent.restart_session("empty-ids"));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(40), listener.accept())
                .await
                .is_err(),
            "empty identities must not auto-start helper"
        );
        assert!(agent.cancel("empty-ids"));

        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        let (_ctx, crx) = oneshot::channel();
        let invalid_res = helpers::run_polkit_helper_session(
            agent.helper_config(),
            helpers::HelperRequest {
                cookie: "bad\ncookie".to_owned(),
                username: "-root".to_owned(),
            },
            None,
            rx,
            crx,
            |_| {},
        )
        .await;
        assert!(matches!(
            invalid_res.outcome,
            Err(ServiceError::InvalidArgs(_))
        ));

        let _r_prompted = agent.enqueue_test_prompt(
            "c-prompted",
            "org.example",
            "Auth",
            "",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        let attempt_id = {
            let mut st = agent.inner.state.write().expect("state");
            st.prompts[0].had_prompt = true;
            st.prompts[0].prompt.info_message = Some("Enter password then OTP".to_owned());
            st.prompts[0].attempt_id
        };
        let _ = agent.inner.finish_session(
            "c-prompted",
            attempt_id,
            &Ok(SubmitOutcome::Failed("Wrong password".to_owned())),
        );
        assert_eq!(agent.snapshot().queue[0].info_message, None);
    });
}

#[test]
fn queued_secret_prompt_failure_clears_info_message() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("queued-info-clear.socket");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let agent = Arc::new(PolkitAgent::offline_with_helpers(PolkitHelperConfig {
        polkit_helper_program: dir.path().join("missing-helper"),
        polkit_helper_socket: Some(sock_path.clone()),
        udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
    }));

    rt.block_on(async {
        let listener = UnixListener::bind(&sock_path).expect("bind");
        agent.attach_runtime(&tokio::runtime::Handle::current());
        let _rx = agent.enqueue_test_prompt(
            "c-queued-info",
            "org.example",
            "Auth",
            "",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        let (stream, _) = listener.accept().await.expect("accept");
        let (read_half, mut write_half) = stream.into_split();
        let mut lines = BufReader::new(read_half).lines();
        assert_eq!(
            lines.next_line().await.expect("user").as_deref(),
            Some("alice")
        );
        assert_eq!(
            lines.next_line().await.expect("cookie").as_deref(),
            Some("c-queued-info")
        );
        write_half
            .write_all(b"PAM_TEXT_INFO Enter password then OTP\n")
            .await
            .expect("info");
        write_half.flush().await.expect("flush info");
        for _ in 0..50 {
            if agent.snapshot().queue[0].info_message.as_deref() == Some("Enter password then OTP")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let a_sub = Arc::clone(&agent);
        let sub_task = tokio::spawn(async move {
            a_sub
                .submit("c-queued-info", "alice", "wrong-pw".to_owned())
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        write_half
            .write_all(b"PAM_PROMPT_ECHO_OFF Password: \n")
            .await
            .expect("prompt");
        write_half.flush().await.expect("flush prompt");
        assert_eq!(
            lines.next_line().await.expect("pw").as_deref(),
            Some("wrong-pw")
        );
        write_half.write_all(b"FAILURE\n").await.expect("fail");
        write_half.flush().await.expect("flush fail");

        let out = sub_task.await.expect("join").expect("ok");
        assert!(matches!(out, SubmitOutcome::Failed(_)));
        let snap = agent.snapshot();
        assert_eq!(snap.queue[0].info_message, None);
    });
}

#[test]
fn abort_attempt_blocks_late_prompt_update() {
    let agent = Arc::new(PolkitAgent::offline());
    let _rx = agent.enqueue_test_prompt(
        "c-abort-late",
        "org.example",
        "Auth",
        "",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );
    let (cancel_tx, _cancel_rx) = oneshot::channel();
    let attempt_id = 42;
    {
        let mut st = agent.inner.state.write().expect("state");
        st.prompts[0].attempt_id = attempt_id;
        st.prompts[0].prompt.session_active = true;
        st.prompts[0].prompt.status = PolkitPromptStatus::Authenticating;
    }
    agent
        .inner
        .active_sessions
        .lock()
        .expect("sessions")
        .insert(
            "c-abort-late".to_owned(),
            submission::ActiveSession {
                attempt_id,
                username: "alice".to_owned(),
                phase: submission::SessionPhase::WaitingReply,
                cancel_tx: Some(cancel_tx),
                response_tx: None,
            },
        );
    agent.inner.abort_attempt("c-abort-late", attempt_id);
    agent.inner.apply_session_update(
        "c-abort-late",
        attempt_id,
        helpers::SessionUpdate::Prompt {
            prompt_text: "Password:".to_owned(),
            echo_on: false,
        },
    );
    let snap = agent.snapshot();
    assert!(!snap.queue[0].session_active);
    assert_eq!(snap.queue[0].prompt_text, None);
    assert_eq!(snap.queue[0].status, PolkitPromptStatus::AwaitingInput);
}

#[test]
fn spawn_polkit_session_rejects_stale_identity_and_attempt() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let agent = Arc::new(PolkitAgent::offline());
    let ids = vec![
        PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        },
        PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(0),
            username: "root".to_owned(),
        },
    ];
    let _rx = agent.enqueue_test_prompt("c-race-guard", "org.example", "Auth", "", ids);
    assert!(agent.select_identity("c-race-guard", "root"));
    let (cancel_tx, mut cancel_rx) = oneshot::channel();
    let root_attempt_id = 55;
    {
        let mut st = agent.inner.state.write().expect("state");
        st.prompts[0].attempt_id = root_attempt_id;
        st.prompts[0].prompt.session_active = true;
    }
    agent
        .inner
        .active_sessions
        .lock()
        .expect("sessions")
        .insert(
            "c-race-guard".to_owned(),
            submission::ActiveSession {
                attempt_id: root_attempt_id,
                username: "root".to_owned(),
                phase: submission::SessionPhase::Starting,
                cancel_tx: Some(cancel_tx),
                response_tx: None,
            },
        );

    let (reply_tx, mut reply_rx) = oneshot::channel();
    let stale_resp = helpers::SessionResponse {
        secret: SecretBytes::from_string("alice-pw".to_owned()),
        reply_tx,
    };
    assert_eq!(
        agent.inner.spawn_polkit_session(
            "c-race-guard",
            "alice",
            Some(12),
            rt.handle(),
            Some(stale_resp),
        ),
        None
    );
    assert_eq!(
        reply_rx.try_recv().expect("cancelled reply").expect("ok"),
        SubmitOutcome::Cancelled
    );
    assert!(cancel_rx.try_recv().is_err(), "root session was cancelled");
    {
        let map = agent.inner.active_sessions.lock().expect("sessions");
        let root_sess = map.get("c-race-guard").expect("root session intact");
        assert_eq!(root_sess.username, "root");
        assert_eq!(root_sess.attempt_id, root_attempt_id);
    }
    assert_eq!(agent.snapshot().queue[0].selected_identity, "root");

    // Identity bounced back to alice with a newer attempt: stale attempt 12 must still fail closed.
    assert!(agent.select_identity("c-race-guard", "alice"));
    let (cancel_tx2, mut cancel_rx2) = oneshot::channel();
    let alice_new_attempt = 77;
    {
        let mut st = agent.inner.state.write().expect("state");
        st.prompts[0].attempt_id = alice_new_attempt;
        st.prompts[0].prompt.session_active = true;
    }
    agent
        .inner
        .active_sessions
        .lock()
        .expect("sessions")
        .insert(
            "c-race-guard".to_owned(),
            submission::ActiveSession {
                attempt_id: alice_new_attempt,
                username: "alice".to_owned(),
                phase: submission::SessionPhase::Starting,
                cancel_tx: Some(cancel_tx2),
                response_tx: None,
            },
        );
    let (reply_tx2, mut reply_rx2) = oneshot::channel();
    let stale_resp2 = helpers::SessionResponse {
        secret: SecretBytes::from_string("alice-pw".to_owned()),
        reply_tx: reply_tx2,
    };
    assert_eq!(
        agent.inner.spawn_polkit_session(
            "c-race-guard",
            "alice",
            Some(12),
            rt.handle(),
            Some(stale_resp2),
        ),
        None
    );
    assert_eq!(
        reply_rx2.try_recv().expect("cancelled reply").expect("ok"),
        SubmitOutcome::Cancelled
    );
    assert!(
        cancel_rx2.try_recv().is_err(),
        "newer alice session was cancelled"
    );
    let map = agent.inner.active_sessions.lock().expect("sessions");
    assert_eq!(
        map.get("c-race-guard")
            .expect("newer alice session intact")
            .attempt_id,
        alice_new_attempt
    );
}
