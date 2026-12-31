// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use super::*;

#[test]
fn helper_defaults_disable_socket_only_for_valid_env_override() {
    let dir = tempfile::tempdir().expect("tempdir");
    let candidate = dir.path().join("polkit-agent-helper-1");
    fs::write(&candidate, "#!/bin/sh\n").expect("write");
    let candidates: Vec<&Path> = vec![&candidate];

    let (prog, sock) = validation::resolve_polkit_helper_defaults_with(None, &candidates);
    assert_eq!(prog, candidate);
    assert_eq!(sock, Some(PathBuf::from(DEFAULT_POLKIT_HELPER_SOCKET)));

    let (prog, sock) =
        validation::resolve_polkit_helper_defaults_with(Some("relative/helper"), &candidates);
    assert_eq!(prog, candidate);
    assert_eq!(sock, Some(PathBuf::from(DEFAULT_POLKIT_HELPER_SOCKET)));

    let custom = "/nix/store/abc/polkit-agent-helper-1";
    let (prog, sock) = validation::resolve_polkit_helper_defaults_with(Some(custom), &candidates);
    assert_eq!(prog, PathBuf::from(custom));
    assert_eq!(sock, None);
}

async fn handle_mock_socket_conn(stream: UnixStream, expected: (&str, &str, &str)) {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    let username = lines.next_line().await.ok().flatten().unwrap_or_default();
    let cookie = lines.next_line().await.ok().flatten().unwrap_or_default();
    let _ = write_half
        .write_all(b"PAM_PROMPT_ECHO_OFF Password: \n")
        .await;
    let _ = write_half.flush().await;
    let Some(password) = lines.next_line().await.ok().flatten() else {
        return;
    };
    let reply = if (username.as_str(), cookie.as_str(), password.as_str()) == expected {
        b"SUCCESS\n".as_slice()
    } else {
        b"PAM_ERROR_MSG Wrong password\nFAILURE\n".as_slice()
    };
    let _ = write_half.write_all(reply).await;
    let _ = write_half.flush().await;
}

async fn handle_slow_socket_conn(stream: UnixStream) {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    let _ = lines.next_line().await;
    let _ = lines.next_line().await;
    let _ = write_half
        .write_all(b"PAM_PROMPT_ECHO_OFF Password: \n")
        .await;
    let _ = write_half.flush().await;
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
}

fn spawn_mock_socket_server(sock_path: &Path) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(sock_path).expect("bind mock socket");
    tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, _) = listener.accept().await.expect("accept");
            handle_mock_socket_conn(stream, ("alice", "sock-cookie", "correct-horse")).await;
        }
        let (stream, _) = listener.accept().await.expect("accept slow");
        handle_slow_socket_conn(stream).await;
    })
}

async fn assert_socket_retry_and_cancel(agent: &Arc<PolkitAgent>, identity: Vec<PolkitIdentity>) {
    let reply1 = agent.enqueue_test_prompt(
        "sock-cookie",
        "org.freedesktop.policykit.exec",
        "Authenticate",
        "",
        identity.clone(),
    );
    let wrong = agent
        .submit("sock-cookie", "alice", "wrong-pass".to_owned())
        .await
        .expect("submit wrong");
    assert_eq!(wrong, SubmitOutcome::Failed("Wrong password".to_owned()));
    assert_eq!(
        agent.snapshot().active.as_ref().map(|p| &p.status),
        Some(&PolkitPromptStatus::Error("Wrong password".to_owned()))
    );

    let right = agent
        .submit("sock-cookie", "alice", "correct-horse".to_owned())
        .await
        .expect("submit right");
    assert_eq!(right, SubmitOutcome::Succeeded);
    assert!(reply1.await.expect("reply1").is_ok());

    let reply2 = agent.enqueue_test_prompt(
        "sock-cancel",
        "org.freedesktop.policykit.exec",
        "Slow socket",
        "",
        identity,
    );
    let agent_bg = Arc::clone(agent);
    let submit_task = tokio::spawn(async move {
        agent_bg
            .submit("sock-cancel", "alice", "pw".to_owned())
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    assert!(agent.cancel("sock-cancel"));
    assert_eq!(
        submit_task.await.expect("join").expect("ok"),
        SubmitOutcome::Cancelled
    );
    assert!(matches!(
        reply2.await.expect("reply2"),
        Err(PolkitDbusError::Cancelled(_))
    ));
}

fn socket_agent(socket_path: PathBuf, helper_program: PathBuf) -> Arc<PolkitAgent> {
    Arc::new(PolkitAgent::offline_with_helpers(PolkitHelperConfig {
        polkit_helper_program: helper_program,
        polkit_helper_socket: Some(socket_path),
        udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
    }))
}

#[test]
fn socket_activated_helper_supports_retry_success_and_cancel() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("agent-helper.socket");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let agent = socket_agent(
        sock_path.clone(),
        PathBuf::from("/nonexistent/polkit-agent-helper-1"),
    );
    let identity = vec![PolkitIdentity {
        kind: "unix-user".to_owned(),
        uid: Some(1000),
        username: "alice".to_owned(),
    }];

    rt.block_on(async {
        let server = spawn_mock_socket_server(&sock_path);
        assert_socket_retry_and_cancel(&agent, identity).await;
        server.abort();
    });
}

#[test]
fn socket_unavailable_falls_back_to_helper_binary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing_socket = dir.path().join("missing-agent-helper.socket");
    let helper = dir.path().join("fallback-polkit-helper.sh");
    fs::write(
        &helper,
        "#!/bin/sh\nIFS= read -r cookie\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r pw\nif [ \"$cookie\" = \"fallback-cookie\" ] && [ \"$pw\" = \"secret\" ]; then\n  echo SUCCESS\n  exit 0\nfi\necho FAILURE\nexit 1\n",
    )
    .expect("write fallback script");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod");

    let agent = socket_agent(missing_socket, helper);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let reply = agent.enqueue_test_prompt(
        "fallback-cookie",
        "org.freedesktop.policykit.exec",
        "Fallback auth",
        "",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );

    let outcome = rt
        .block_on(agent.submit("fallback-cookie", "alice", "secret".to_owned()))
        .expect("submit");
    assert_eq!(outcome, SubmitOutcome::Succeeded);
    assert!(rt.block_on(reply).expect("reply").is_ok());
}

async fn wait_for_snapshot(
    agent: &PolkitAgent,
    predicate: impl Fn(&PolkitSnapshot) -> bool,
) -> PolkitSnapshot {
    for _ in 0..100 {
        let snap = agent.snapshot();
        if predicate(&snap) {
            return snap;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    agent.snapshot()
}

fn alice_and_root() -> Vec<PolkitIdentity> {
    vec![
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
    ]
}

#[test]
fn socket_auto_starts_and_keeps_stream_open_for_multistep_pam() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("multistep.socket");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let agent = socket_agent(
        sock_path.clone(),
        PathBuf::from("/nonexistent/polkit-agent-helper-1"),
    );
    let connections = Arc::new(AtomicUsize::new(0));
    let conn_counter = Arc::clone(&connections);

    rt.block_on(async {
        let listener = UnixListener::bind(&sock_path).expect("bind");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            conn_counter.fetch_add(1, Ordering::AcqRel);
            let (read_half, mut write_half) = stream.into_split();
            let mut lines = BufReader::new(read_half).lines();
            assert_eq!(
                lines.next_line().await.expect("username").as_deref(),
                Some("alice")
            );
            assert_eq!(
                lines.next_line().await.expect("cookie").as_deref(),
                Some("multi-cookie")
            );
            let _ = write_half
                .write_all(
                    b"PAM_TEXT_INFO Enter password then code\nPAM_PROMPT_ECHO_OFF Password: \n",
                )
                .await;
            let _ = write_half.flush().await;
            assert_eq!(
                lines.next_line().await.expect("pw-1").as_deref(),
                Some("pw-1")
            );
            let _ = write_half
                .write_all(b"PAM_PROMPT_ECHO_ON Verification code: \n")
                .await;
            let _ = write_half.flush().await;
            assert_eq!(
                lines.next_line().await.expect("bad otp").as_deref(),
                Some("000000")
            );
            let _ = write_half
                .write_all(b"PAM_ERROR_MSG Invalid code\nPAM_PROMPT_ECHO_ON Verification code: \n")
                .await;
            let _ = write_half.flush().await;
            assert_eq!(
                lines.next_line().await.expect("good otp").as_deref(),
                Some("123456")
            );
            let _ = write_half.write_all(b"SUCCESS\n").await;
            let _ = write_half.flush().await;
        });

        agent.attach_runtime(&tokio::runtime::Handle::current());
        let reply = agent.enqueue_test_prompt(
            "multi-cookie",
            "org.freedesktop.policykit.exec",
            "Multi-step auth",
            "",
            alice_and_root(),
        );

        let snap = wait_for_snapshot(&agent, |s| {
            s.active
                .as_ref()
                .is_some_and(|p| p.prompt_text.as_deref() == Some("Password:"))
        })
        .await;
        let active = snap.active.expect("active prompt");
        assert!(active.session_active);
        assert!(!active.echo_on);
        assert_eq!(
            active.info_message.as_deref(),
            Some("Enter password then code")
        );
        assert_eq!(active.status, PolkitPromptStatus::AwaitingInput);

        let step2 = agent
            .submit("multi-cookie", "alice", "pw-1".to_owned())
            .await
            .expect("submit step1");
        assert_eq!(
            step2,
            SubmitOutcome::NeedsInput {
                prompt_text: "Verification code:".to_owned(),
                echo_on: true,
                info_message: Some("Enter password then code".to_owned()),
                error_message: None,
            }
        );

        let retry_otp = agent
            .submit("multi-cookie", "alice", "000000".to_owned())
            .await
            .expect("submit bad otp");
        assert_eq!(
            retry_otp,
            SubmitOutcome::NeedsInput {
                prompt_text: "Verification code:".to_owned(),
                echo_on: true,
                info_message: Some("Enter password then code".to_owned()),
                error_message: Some("Invalid code".to_owned()),
            }
        );

        let done = agent
            .submit("multi-cookie", "alice", "123456".to_owned())
            .await
            .expect("submit good otp");
        assert_eq!(done, SubmitOutcome::Succeeded);
        assert!(reply.await.expect("reply").is_ok());
        assert_eq!(connections.load(Ordering::Acquire), 1);
        server.await.expect("server join");
    });
}

#[test]
fn socket_promptless_pam_succeeds_without_submit_and_supports_retry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("fprint.socket");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let agent = socket_agent(
        sock_path.clone(),
        PathBuf::from("/nonexistent/polkit-agent-helper-1"),
    );

    rt.block_on(async {
        let listener = UnixListener::bind(&sock_path).expect("bind");
        let server = tokio::spawn(async move {
            // First attempt times out.
            let (stream1, _) = listener.accept().await.expect("accept 1");
            let (r1, mut w1) = stream1.into_split();
            let mut l1 = BufReader::new(r1).lines();
            let _ = l1.next_line().await;
            let _ = l1.next_line().await;
            let _ = w1
                .write_all(b"PAM_TEXT_INFO Place your finger on the reader\n")
                .await;
            let _ = w1.flush().await;
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            let _ = w1
                .write_all(b"PAM_ERROR_MSG Verification timed out\nFAILURE\n")
                .await;
            let _ = w1.flush().await;

            // Retry succeeds with no PAM_PROMPT_*.
            let (stream2, _) = listener.accept().await.expect("accept 2");
            let (r2, mut w2) = stream2.into_split();
            let mut l2 = BufReader::new(r2).lines();
            let _ = l2.next_line().await;
            let _ = l2.next_line().await;
            let _ = w2.write_all(b"PAM_TEXT_INFO Touch security key\n").await;
            let _ = w2.flush().await;
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            let _ = w2.write_all(b"SUCCESS\n").await;
            let _ = w2.flush().await;
        });

        agent.attach_runtime(&tokio::runtime::Handle::current());
        let reply = agent.enqueue_test_prompt(
            "fprint-cookie",
            "org.freedesktop.policykit.exec",
            "Biometric auth",
            "",
            alice_and_root(),
        );

        let info_snap = wait_for_snapshot(&agent, |s| {
            s.active.as_ref().is_some_and(|p| {
                p.info_message.as_deref() == Some("Place your finger on the reader")
            })
        })
        .await;
        let active = info_snap.active.expect("active");
        assert_eq!(active.status, PolkitPromptStatus::Authenticating);
        assert!(active.prompt_text.is_none());
        assert!(active.session_active);

        let failed_snap = wait_for_snapshot(&agent, |s| {
            s.active
                .as_ref()
                .is_some_and(|p| matches!(p.status, PolkitPromptStatus::Error(_)))
        })
        .await;
        let failed = failed_snap.active.expect("failed active");
        assert_eq!(
            failed.status,
            PolkitPromptStatus::Error("Verification timed out".to_owned())
        );
        assert!(!failed.session_active);

        assert!(agent.restart_session("fprint-cookie"));
        let touch_snap = wait_for_snapshot(&agent, |s| {
            s.active
                .as_ref()
                .is_some_and(|p| p.info_message.as_deref() == Some("Touch security key"))
        })
        .await;
        assert!(touch_snap.active.is_some());

        assert!(reply.await.expect("reply").is_ok());
        assert!(agent.snapshot().queue.is_empty());
        server.await.expect("server join");
    });
}

#[test]
fn socket_identity_switch_aborts_prior_session_and_starts_new_identity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("switch.socket");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let agent = socket_agent(
        sock_path.clone(),
        PathBuf::from("/nonexistent/polkit-agent-helper-1"),
    );

    rt.block_on(async {
        let listener = UnixListener::bind(&sock_path).expect("bind");
        let (first_closed_tx, first_closed_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (s1, _) = listener.accept().await.expect("accept alice");
            let (r1, mut w1) = s1.into_split();
            let mut l1 = BufReader::new(r1).lines();
            assert_eq!(
                l1.next_line().await.expect("alice username").as_deref(),
                Some("alice")
            );
            let _ = l1.next_line().await;
            let _ = w1
                .write_all(b"PAM_TEXT_INFO Place your finger on the reader\n")
                .await;
            let _ = w1.flush().await;
            let closed = tokio::spawn(async move {
                while let Ok(Some(_)) = l1.next_line().await {}
                let _ = first_closed_tx.send(());
            });

            let (s2, _) = listener.accept().await.expect("accept root");
            let (r2, mut w2) = s2.into_split();
            let mut l2 = BufReader::new(r2).lines();
            assert_eq!(
                l2.next_line().await.expect("root username").as_deref(),
                Some("root")
            );
            assert_eq!(
                l2.next_line().await.expect("switch cookie").as_deref(),
                Some("switch-cookie")
            );
            let _ = w2.write_all(b"PAM_PROMPT_ECHO_OFF Password: \n").await;
            let _ = w2.flush().await;
            assert_eq!(
                l2.next_line().await.expect("root password").as_deref(),
                Some("root-pw")
            );
            let _ = w2.write_all(b"SUCCESS\n").await;
            let _ = w2.flush().await;
            let _ = closed.await;
        });

        agent.attach_runtime(&tokio::runtime::Handle::current());
        let reply = agent.enqueue_test_prompt(
            "switch-cookie",
            "org.freedesktop.policykit.exec",
            "Switch identity",
            "",
            alice_and_root(),
        );
        let _ = wait_for_snapshot(&agent, |s| {
            s.active.as_ref().is_some_and(|p| p.info_message.is_some())
        })
        .await;

        assert!(agent.select_identity("switch-cookie", "root"));
        tokio::time::timeout(std::time::Duration::from_secs(2), first_closed_rx)
            .await
            .expect("prior session closed")
            .expect("close signal");

        let root_snap = wait_for_snapshot(&agent, |s| {
            s.active.as_ref().is_some_and(|p| {
                p.selected_identity == "root" && p.prompt_text.as_deref() == Some("Password:")
            })
        })
        .await;
        assert!(
            root_snap
                .active
                .expect("root active")
                .info_message
                .is_none()
        );

        let outcome = agent
            .submit("switch-cookie", "root", "root-pw".to_owned())
            .await
            .expect("submit root");
        assert_eq!(outcome, SubmitOutcome::Succeeded);
        assert!(reply.await.expect("reply").is_ok());
        server.await.expect("server join");
    });
}

#[test]
fn socket_starts_next_queued_prompt_only_after_front_finishes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("queue.socket");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let agent = socket_agent(
        sock_path.clone(),
        PathBuf::from("/nonexistent/polkit-agent-helper-1"),
    );

    rt.block_on(async {
        let listener = UnixListener::bind(&sock_path).expect("bind");
        let (seen_tx, mut seen_rx) = tokio::sync::mpsc::channel(4);
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.expect("accept");
                let (r, mut w) = stream.into_split();
                let mut lines = BufReader::new(r).lines();
                let _user = lines
                    .next_line()
                    .await
                    .expect("queue username")
                    .unwrap_or_default();
                let cookie = lines
                    .next_line()
                    .await
                    .expect("queue cookie")
                    .unwrap_or_default();
                let _ = seen_tx.send(cookie).await;
                let _ = w.write_all(b"PAM_TEXT_INFO Waiting\n").await;
                let _ = w.flush().await;
                while let Ok(Some(_)) = lines.next_line().await {}
            }
        });

        agent.attach_runtime(&tokio::runtime::Handle::current());
        let _r1 =
            agent.enqueue_test_prompt("q-1", "org.example.one", "First", "", alice_and_root());
        let _r2 =
            agent.enqueue_test_prompt("q-2", "org.example.two", "Second", "", alice_and_root());

        assert_eq!(seen_rx.recv().await.as_deref(), Some("q-1"));
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        assert!(seen_rx.try_recv().is_err(), "queued prompt q-2 must wait");

        assert!(agent.cancel("q-1"));
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), seen_rx.recv())
                .await
                .expect("q-2 started")
                .as_deref(),
            Some("q-2")
        );
        assert!(agent.cancel("q-2"));
        server.await.expect("server join");
    });
}

#[test]
fn converse_drains_buffered_responses_on_terminal_lines() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");

    rt.block_on(async {
        for (wire, expected) in [
            (b"SUCCESS\n".as_slice(), SubmitOutcome::Succeeded),
            (
                b"PAM_ERROR_MSG Denied\nFAILURE\n".as_slice(),
                SubmitOutcome::Failed("Denied".to_owned()),
            ),
            (
                b"".as_slice(),
                SubmitOutcome::Failed("Authentication failed".to_owned()),
            ),
        ] {
            for _ in 0..40 {
                let (mut server_end, client_end) = tokio::io::duplex(256);
                let (read_half, write_half) = tokio::io::split(client_end);
                tokio::io::AsyncWriteExt::write_all(&mut server_end, wire)
                    .await
                    .expect("write wire");
                drop(server_end);

                let (resp_tx, resp_rx) = tokio::sync::mpsc::channel(4);
                let (reply_tx, reply_rx) = oneshot::channel();
                resp_tx
                    .send(helpers::SessionResponse {
                        secret: SecretBytes::from_string("pw".to_owned()),
                        reply_tx,
                    })
                    .await
                    .expect("buffer response");
                let (_cancel_tx, mut cancel_rx) = oneshot::channel();
                let res = helpers::converse_with_helper(
                    read_half,
                    Some(write_half),
                    None,
                    resp_rx,
                    &mut cancel_rx,
                    |_| {},
                )
                .await;
                let helpers::SessionResult { outcome, waiters } = res;
                assert_eq!(
                    outcome.as_ref().expect("outcome"),
                    &expected,
                    "unexpected outcome for wire {wire:?}"
                );
                assert_eq!(waiters.len(), 1, "buffered response waiter lost");
                helpers::SessionResult {
                    outcome: Ok(SubmitOutcome::Cancelled),
                    waiters,
                }
                .resolve_waiters(outcome);
                assert_eq!(reply_rx.await.expect("reply").expect("ok"), expected);
            }
        }
    });
}
