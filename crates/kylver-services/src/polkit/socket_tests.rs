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
