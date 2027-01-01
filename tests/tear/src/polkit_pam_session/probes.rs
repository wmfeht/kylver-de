// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kylver_services::ServiceError;
use kylver_services::polkit::{
    DEFAULT_UDISKSCTL_PROGRAM, PolkitAgent, PolkitHelperConfig, PolkitIdentity, PolkitPromptStatus,
    SubmitOutcome, parse_polkit_identities,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use zbus::zvariant::OwnedValue;

use super::ops::{WAIT_TIMEOUT, fail};
use super::{LineProbeMode, PpsApp};

struct AcceptedConn {
    username: String,
    cookie: String,
    lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    writer: tokio::net::unix::OwnedWriteHalf,
}

struct TestRig {
    _dir: tempfile::TempDir,
    listener: UnixListener,
    agent: Arc<PolkitAgent>,
}

impl TestRig {
    fn new(rt: &tokio::runtime::Handle, name: &str) -> Result<Self, (String, String)> {
        let dir = tempfile::tempdir().map_err(|e| fail("pps-probe-tmp", format!("{e}")))?;
        let sock_path = dir.path().join(format!("{name}.socket"));
        let listener = {
            let _guard = rt.enter();
            UnixListener::bind(&sock_path).map_err(|e| fail("pps-probe-bind", format!("{e}")))?
        };
        let agent = Arc::new(PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: dir.path().join("missing-helper"),
            polkit_helper_socket: Some(sock_path),
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        }));
        agent.attach_runtime(rt);
        Ok(Self {
            _dir: dir,
            listener,
            agent,
        })
    }
}

fn user_id(uid: u32, username: &str) -> PolkitIdentity {
    PolkitIdentity {
        kind: "unix-user".to_owned(),
        uid: Some(uid),
        username: username.to_owned(),
    }
}

async fn accept_with_header(
    listener: &UnixListener,
    label: &str,
) -> Result<AcceptedConn, (String, String)> {
    let (stream, _) = tokio::time::timeout(WAIT_TIMEOUT, listener.accept())
        .await
        .map_err(|_| fail(label, "timed out accepting helper connection"))?
        .map_err(|e| fail(label, format!("accept failed: {e}")))?;
    read_header(stream, label).await
}

async fn read_header(stream: UnixStream, label: &str) -> Result<AcceptedConn, (String, String)> {
    let (read_half, write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    let username = tokio::time::timeout(WAIT_TIMEOUT, lines.next_line())
        .await
        .map_err(|_| fail(label, "timed out reading username header"))?
        .map_err(|e| fail(label, format!("username read error: {e}")))?
        .ok_or_else(|| fail(label, "eof reading username header"))?;
    let cookie = tokio::time::timeout(WAIT_TIMEOUT, lines.next_line())
        .await
        .map_err(|_| fail(label, "timed out reading cookie header"))?
        .map_err(|e| fail(label, format!("cookie read error: {e}")))?
        .ok_or_else(|| fail(label, "eof reading cookie header"))?;
    Ok(AcceptedConn {
        username,
        cookie,
        lines,
        writer: write_half,
    })
}

async fn write_wire(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    bytes: &[u8],
    label: &str,
) -> Result<(), (String, String)> {
    writer
        .write_all(bytes)
        .await
        .map_err(|e| fail(label, format!("write failed: {e}")))?;
    writer
        .flush()
        .await
        .map_err(|e| fail(label, format!("flush failed: {e}")))
}

async fn wait_agent_snap(
    agent: &PolkitAgent,
    label: &str,
    pred: impl Fn(&kylver_services::polkit::PolkitSnapshot) -> bool,
) -> Result<(), (String, String)> {
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let snap = agent.snapshot();
        if pred(&snap) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(fail(
                label,
                format!("timed out waiting for snapshot; snap={snap:?}"),
            ));
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn wait_eof(
    lines: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    label: &str,
) -> Result<(), (String, String)> {
    match tokio::time::timeout(WAIT_TIMEOUT, lines.next_line()).await {
        Ok(Ok(None)) | Ok(Err(_)) => Ok(()),
        Ok(Ok(Some(line))) => Err(fail(
            label,
            format!("unexpected data sent before close: {line:?}"),
        )),
        Err(_) => Err(fail(label, "timed out waiting for socket eof")),
    }
}

async fn assert_no_extra_data(
    lines: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    label: &str,
) -> Result<(), (String, String)> {
    match tokio::time::timeout(Duration::from_millis(25), lines.next_line()).await {
        Err(_) | Ok(Ok(None)) | Ok(Err(_)) => Ok(()),
        Ok(Ok(Some(line))) => Err(fail(
            label,
            format!("unexpected secret/line written to helper: {line:?}"),
        )),
    }
}

pub(super) fn restart_and_select_race_probe(app: &mut PpsApp) -> Result<(), (String, String)> {
    let rig = TestRig::new(app.rt.handle(), "h18-race")?;
    app.rt.block_on(async {
        let ids = vec![user_id(1000, "alice"), user_id(0, "root")];
        let _rx = rig
            .agent
            .enqueue_test_prompt("h18-wait", "org.example", "Auth", "", ids.clone());
        let AcceptedConn {
            username: u1,
            cookie: c1,
            lines: mut l1,
            writer: mut w1,
        } = accept_with_header(&rig.listener, "pps-h18-accept").await?;
        if (u1.as_str(), c1.as_str()) != ("alice", "h18-wait") {
            return Err(fail("pps-h18-header", format!("got ({u1:?}, {c1:?})")));
        }

        let a_sub = Arc::clone(&rig.agent);
        let sub_task =
            tokio::spawn(async move { a_sub.submit("h18-wait", "alice", "pw".to_owned()).await });
        wait_agent_snap(&rig.agent, "pps-h18-queued", |s| {
            s.active
                .as_ref()
                .is_some_and(|p| p.status == PolkitPromptStatus::Authenticating)
        })
        .await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
        if rig.agent.restart_session("h18-wait") {
            return Err(fail(
                "pps-h18-restart-clobbered-waiting",
                "restart_session returned true while WaitingReply (QueuedSecret)",
            ));
        }
        if tokio::time::timeout(Duration::from_millis(20), rig.listener.accept())
            .await
            .is_ok()
        {
            return Err(fail(
                "pps-h18-restart-opened-conn",
                "restart_session opened second connection while WaitingReply",
            ));
        }
        write_wire(&mut w1, b"PAM_PROMPT_ECHO_OFF Password: \n", "pps-h18-pw").await?;
        let pw = tokio::time::timeout(WAIT_TIMEOUT, l1.next_line())
            .await
            .map_err(|_| fail("pps-h18-pw-recv", "timed out waiting for password"))?
            .map_err(|e| fail("pps-h18-pw-recv", format!("{e}")))?;
        if pw.as_deref() != Some("pw") {
            return Err(fail("pps-h18-pw-val", format!("expected pw, got {pw:?}")));
        }
        if rig.agent.restart_session("h18-wait") {
            return Err(fail(
                "pps-h18-restart-clobbered-inflight",
                "restart_session returned true while WaitingReply (in-flight)",
            ));
        }
        write_wire(&mut w1, b"FAILURE\n", "pps-h18-fail").await?;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, sub_task)
            .await
            .map_err(|_| fail("pps-h18-join", "submit join timeout"))?;
        let _ = rig.agent.cancel("h18-wait");

        // Race select_identity("root") and restart_session against initial auto-start.
        // An already-connecting alice socket may arrive after root in OS accept order,
        // so assert every alice conn is aborted with EOF and cannot complete the root prompt.
        for iter in 0..8 {
            let cookie = format!("h18-sel-{iter}");
            let mut reply_rx = rig.agent.enqueue_test_prompt(
                cookie.clone(),
                "org.example",
                "Auth",
                "",
                ids.clone(),
            );
            let switched = rig.agent.select_identity(&cookie, "root");
            let restarted = rig.agent.restart_session(&cookie);
            if !switched || !restarted {
                return Err(fail(
                    "pps-h18-race-api",
                    format!("iter {iter}: switched={switched} restarted={restarted}"),
                ));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            let mut conns = Vec::new();
            while let Ok(Ok((stream, _))) =
                tokio::time::timeout(Duration::from_millis(10), rig.listener.accept()).await
            {
                if let Ok(conn) = read_header(stream, "pps-h18-race-hdr").await
                    && conn.cookie == cookie
                {
                    conns.push(conn);
                }
            }
            let mut root_conns = Vec::new();
            for mut conn in conns {
                if conn.username == "alice" {
                    let _ = conn.writer.write_all(b"SUCCESS\n").await;
                    let _ = conn.writer.flush().await;
                    wait_eof(&mut conn.lines, "pps-h18-race-alice-eof").await?;
                } else if conn.username == "root" {
                    root_conns.push(conn);
                }
            }
            if root_conns.is_empty() {
                return Err(fail(
                    "pps-h18-race-no-root",
                    format!("iter {iter}: no root connection observed"),
                ));
            }
            let snap = rig.agent.snapshot();
            let prompt = snap.queue.iter().find(|p| p.cookie == cookie);
            if !prompt.is_some_and(|p| p.selected_identity == "root" && p.session_active) {
                return Err(fail(
                    "pps-h18-race-selected",
                    format!("iter {iter}: expected live root prompt, got {prompt:?}"),
                ));
            }
            if reply_rx.try_recv().is_ok() {
                return Err(fail(
                    "pps-h18-race-stale-reply",
                    format!("iter {iter}: stale alice SUCCESS completed root prompt"),
                ));
            }
            let _ = rig.agent.cancel(&cookie);
            drop(root_conns);
        }
        check_submit_vs_select_identity_race(&rig, &ids).await?;
        Ok(())
    })
}

async fn check_submit_vs_select_identity_race(
    rig: &TestRig,
    ids: &[PolkitIdentity],
) -> Result<(), (String, String)> {
    for iter in 0..8 {
        let cookie = format!("h18-subsel-{iter}");
        let mut reply_rx =
            rig.agent
                .enqueue_test_prompt(cookie.clone(), "org.example", "Auth", "", ids.to_vec());
        let mut initial = accept_with_header(&rig.listener, "pps-h18-subsel-init").await?;
        if initial.username != "alice" {
            return Err(fail(
                "pps-h18-subsel-init-user",
                format!("iter {iter}: expected alice, got {:?}", initial.username),
            ));
        }
        if iter >= 4 {
            write_wire(
                &mut initial.writer,
                b"PAM_PROMPT_ECHO_OFF Password: \n",
                "pps-h18-subsel-pw",
            )
            .await?;
            wait_agent_snap(&rig.agent, "pps-h18-subsel-await", |s| {
                s.queue.iter().any(|p| {
                    p.cookie == cookie
                        && p.status == PolkitPromptStatus::AwaitingInput
                        && p.prompt_text.is_some()
                })
            })
            .await?;
        }
        let a_sub = Arc::clone(&rig.agent);
        let c_sub = cookie.clone();
        let sub_task =
            tokio::spawn(async move { a_sub.submit(&c_sub, "alice", "alice-pw".to_owned()).await });
        let a_sel = Arc::clone(&rig.agent);
        let c_sel = cookie.clone();
        let sel_task = tokio::spawn(async move { a_sel.select_identity(&c_sel, "root") });
        let switched = tokio::time::timeout(WAIT_TIMEOUT, sel_task)
            .await
            .map_err(|_| fail("pps-h18-subsel-sel-timeout", "select_identity timeout"))?
            .map_err(|e| fail("pps-h18-subsel-sel-join", format!("{e}")))?;
        if !switched {
            return Err(fail(
                "pps-h18-subsel-sel-false",
                format!("iter {iter}: select_identity(root) returned false"),
            ));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut conns = vec![initial];
        while let Ok(Ok((stream, _))) =
            tokio::time::timeout(Duration::from_millis(10), rig.listener.accept()).await
        {
            if let Ok(conn) = read_header(stream, "pps-h18-subsel-hdr").await
                && conn.cookie == cookie
            {
                conns.push(conn);
            }
        }
        let snap = rig.agent.snapshot();
        let prompt = snap.queue.iter().find(|p| p.cookie == cookie);
        let Some(winner) = prompt.map(|p| p.selected_identity.clone()) else {
            return Err(fail(
                "pps-h18-subsel-missing",
                format!("iter {iter}: prompt missing from snapshot: {snap:?}"),
            ));
        };
        let mut winner_conns = Vec::new();
        for mut conn in conns {
            if conn.username == winner {
                winner_conns.push(conn);
            } else {
                let _ = conn.writer.write_all(b"SUCCESS\n").await;
                let _ = conn.writer.flush().await;
                // A stale alice socket may still receive alice-pw if submit raced just before cancel.
                let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
                loop {
                    let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
                    match tokio::time::timeout(remain, conn.lines.next_line()).await {
                        Ok(Ok(None)) | Ok(Err(_)) => break,
                        Ok(Ok(Some(line))) if conn.username == "alice" && line == "alice-pw" => {}
                        Ok(Ok(Some(line))) => {
                            return Err(fail(
                                "pps-h18-subsel-stale-data",
                                format!("iter {iter}: unexpected data on stale socket: {line:?}"),
                            ));
                        }
                        Err(_) => {
                            return Err(fail(
                                "pps-h18-subsel-stale-eof",
                                format!(
                                    "iter {iter}: stale {:?} socket stayed open for winner {winner:?}",
                                    conn.username
                                ),
                            ));
                        }
                    }
                }
            }
        }
        if winner_conns.is_empty() || !prompt.is_some_and(|p| p.session_active) {
            return Err(fail(
                "pps-h18-subsel-no-winner",
                format!(
                    "iter {iter}: winner={winner:?} conns={} prompt={prompt:?}",
                    winner_conns.len()
                ),
            ));
        }
        if reply_rx.try_recv().is_ok() {
            return Err(fail(
                "pps-h18-subsel-stale-reply",
                format!("iter {iter}: stale SUCCESS resolved {winner:?} prompt"),
            ));
        }
        let _ = rig.agent.cancel(&cookie);
        drop(winner_conns);
        let sub_out = tokio::time::timeout(WAIT_TIMEOUT, sub_task)
            .await
            .map_err(|_| fail("pps-h18-subsel-sub-timeout", "submit join timeout"))?
            .map_err(|e| fail("pps-h18-subsel-sub-join", format!("{e}")))?;
        if matches!(sub_out, Ok(SubmitOutcome::Succeeded)) {
            return Err(fail(
                "pps-h18-subsel-succeeded",
                format!("iter {iter}: stale SUCCESS produced Succeeded"),
            ));
        }
    }
    Ok(())
}

pub(super) fn queued_secret_echo_on_probe(app: &mut PpsApp) -> Result<(), (String, String)> {
    let rig = TestRig::new(app.rt.handle(), "m1-echo-on")?;
    app.rt.block_on(async {
        let _rx = rig.agent.enqueue_test_prompt(
            "m1-echo",
            "org.example",
            "Auth",
            "",
            vec![user_id(1000, "alice")],
        );
        let AcceptedConn {
            mut lines,
            mut writer,
            ..
        } = accept_with_header(&rig.listener, "pps-m1-accept").await?;
        write_wire(&mut writer, b"PAM_TEXT_INFO Verify OTP\n", "pps-m1-info").await?;
        wait_agent_snap(&rig.agent, "pps-m1-info-snap", |s| {
            s.active
                .as_ref()
                .is_some_and(|p| p.info_message.as_deref() == Some("Verify OTP"))
        })
        .await?;

        let a_sub = Arc::clone(&rig.agent);
        let sub_task = tokio::spawn(async move {
            a_sub
                .submit("m1-echo", "alice", "never-send-to-echo-on".to_owned())
                .await
        });
        tokio::time::sleep(Duration::from_millis(15)).await;
        write_wire(
            &mut writer,
            b"PAM_PROMPT_ECHO_ON OTP code: \n",
            "pps-m1-prompt-on",
        )
        .await?;
        let out = tokio::time::timeout(WAIT_TIMEOUT, sub_task)
            .await
            .map_err(|_| fail("pps-m1-timeout", "submit timed out"))?
            .map_err(|e| fail("pps-m1-join", format!("{e}")))?
            .map_err(|e| fail("pps-m1-err", format!("{e}")))?;
        let expected = SubmitOutcome::NeedsInput {
            prompt_text: "OTP code:".to_owned(),
            echo_on: true,
            info_message: Some("Verify OTP".to_owned()),
            error_message: None,
        };
        if out != expected {
            return Err(fail(
                "pps-m1-echo-on-outcome",
                format!("expected {expected:?}, got {out:?}"),
            ));
        }
        assert_no_extra_data(&mut lines, "pps-m1-echo-on-leaked-secret").await?;
        let snap = rig.agent.snapshot();
        let active = snap.active.as_ref();
        if !active.is_some_and(|p| {
            p.echo_on && p.session_active && p.status == PolkitPromptStatus::AwaitingInput
        }) {
            return Err(fail(
                "pps-m1-echo-on-snap",
                format!("unexpected snapshot after ECHO_ON: {active:?}"),
            ));
        }
        let _ = rig.agent.cancel("m1-echo");
        Ok(())
    })
}

pub(super) fn closed_waiter_echo_off_probe(app: &mut PpsApp) -> Result<(), (String, String)> {
    let rig = TestRig::new(app.rt.handle(), "m1-closed")?;
    app.rt.block_on(async {
        for iter in 0..8 {
            let cookie = format!("m1-closed-{iter}");
            let _rx = rig.agent.enqueue_test_prompt(
                cookie.clone(),
                "org.example",
                "Auth",
                "",
                vec![user_id(1000, "alice")],
            );
            let AcceptedConn {
                mut lines,
                mut writer,
                ..
            } = accept_with_header(&rig.listener, "pps-m1c-accept").await?;
            let a_sub = Arc::clone(&rig.agent);
            let c_sub = cookie.clone();
            let sub_task = tokio::spawn(async move {
                a_sub
                    .submit(&c_sub, "alice", "closed-waiter-secret".to_owned())
                    .await
            });
            let require_eof = iter < 4;
            if require_eof {
                let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
                while rig.agent.restart_session(&cookie) {
                    // Only returns true if submit() hasn't entered WaitingReply yet.
                    let accepted = accept_with_header(&rig.listener, "pps-m1c-reaccept").await?;
                    lines = accepted.lines;
                    writer = accepted.writer;
                    if tokio::time::Instant::now() >= deadline {
                        sub_task.abort();
                        return Err(fail("pps-m1c-waiting", "submit never entered WaitingReply"));
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            } else {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            sub_task.abort();
            let _ = sub_task.await;
            let _ = writer.write_all(b"PAM_PROMPT_ECHO_OFF Password: \n").await;
            let _ = writer.flush().await;
            assert_no_extra_data(&mut lines, "pps-m1c-leaked-secret").await?;
            let closed = if require_eof {
                wait_eof(&mut lines, "pps-m1c-eof").await?;
                true
            } else {
                matches!(
                    tokio::time::timeout(Duration::from_millis(60), lines.next_line()).await,
                    Ok(Ok(None)) | Ok(Err(_))
                )
            };
            if closed {
                let snap = rig.agent.snapshot();
                let prompt = snap.queue.iter().find(|p| p.cookie == cookie);
                if !prompt.is_some_and(|p| !p.session_active && p.prompt_text.is_none()) {
                    return Err(fail(
                        "pps-m1c-still-active",
                        format!("iter {iter}: prompt still active after closed submit: {prompt:?}"),
                    ));
                }
            }
            let _ = rig.agent.cancel(&cookie);
        }
        Ok(())
    })
}

pub(super) fn identity_switch_stale_success_probe(
    app: &mut PpsApp,
) -> Result<(), (String, String)> {
    let rig = TestRig::new(app.rt.handle(), "m2-stale")?;
    app.rt.block_on(async {
        let ids = vec![user_id(1000, "alice"), user_id(0, "root")];
        let mut reply_rx =
            rig.agent
                .enqueue_test_prompt("m2-c1", "org.example", "Auth", "", ids.clone());
        let AcceptedConn {
            username: u1,
            lines: mut l1,
            writer: mut w1,
            ..
        } = accept_with_header(&rig.listener, "pps-m2-acc1").await?;
        if u1 != "alice" {
            return Err(fail("pps-m2-u1", format!("expected alice, got {u1:?}")));
        }
        write_wire(&mut w1, b"PAM_TEXT_INFO Alice info\n", "pps-m2-info").await?;
        wait_agent_snap(&rig.agent, "pps-m2-info-snap", |s| {
            s.active
                .as_ref()
                .is_some_and(|p| p.info_message.as_deref() == Some("Alice info"))
        })
        .await?;

        if !rig.agent.select_identity("m2-c1", "root") {
            return Err(fail(
                "pps-m2-switch",
                "select_identity(root) returned false",
            ));
        }
        wait_eof(&mut l1, "pps-m2-old-closed").await?;
        let AcceptedConn {
            username: u2,
            lines: mut l2,
            writer: mut w2,
            ..
        } = accept_with_header(&rig.listener, "pps-m2-acc2").await?;
        if u2 != "root" {
            return Err(fail("pps-m2-u2", format!("expected root, got {u2:?}")));
        }
        // Stale SUCCESS on retired alice socket must not complete root prompt.
        let _ = w1.write_all(b"SUCCESS\n").await;
        let _ = w1.flush().await;
        tokio::time::sleep(Duration::from_millis(25)).await;
        let snap = rig.agent.snapshot();
        if !snap.active.as_ref().is_some_and(|p| {
            p.cookie == "m2-c1"
                && p.selected_identity == "root"
                && p.info_message.is_none()
                && p.session_active
        }) {
            return Err(fail(
                "pps-m2-stale-success-completed",
                format!("stale alice SUCCESS disrupted root prompt: {snap:?}"),
            ));
        }
        if reply_rx.try_recv().is_ok() {
            return Err(fail(
                "pps-m2-stale-reply",
                "stale alice SUCCESS resolved BeginAuthentication reply",
            ));
        }

        write_wire(&mut w2, b"PAM_PROMPT_ECHO_OFF Password: \n", "pps-m2-pw").await?;
        wait_agent_snap(&rig.agent, "pps-m2-await", |s| {
            s.active.as_ref().is_some_and(|p| {
                p.status == PolkitPromptStatus::AwaitingInput && p.prompt_text.is_some()
            })
        })
        .await?;
        let a_sub = Arc::clone(&rig.agent);
        let sub_task =
            tokio::spawn(async move { a_sub.submit("m2-c1", "root", "root-pw".to_owned()).await });
        let pw = tokio::time::timeout(WAIT_TIMEOUT, l2.next_line())
            .await
            .map_err(|_| fail("pps-m2-pw-read", "timed out reading root password"))?
            .map_err(|e| fail("pps-m2-pw-read", format!("{e}")))?;
        if pw.as_deref() != Some("root-pw") {
            return Err(fail("pps-m2-pw-val", format!("got {pw:?}")));
        }
        write_wire(&mut w2, b"SUCCESS\n", "pps-m2-ok").await?;
        let out = tokio::time::timeout(WAIT_TIMEOUT, sub_task)
            .await
            .map_err(|_| fail("pps-m2-sub-timeout", "submit timed out"))?
            .map_err(|e| fail("pps-m2-sub-join", format!("{e}")))?
            .map_err(|e| fail("pps-m2-sub-err", format!("{e}")))?;
        if out != SubmitOutcome::Succeeded {
            return Err(fail("pps-m2-sub-out", format!("got {out:?}")));
        }
        if !matches!(
            tokio::time::timeout(WAIT_TIMEOUT, reply_rx).await,
            Ok(Ok(Ok(())))
        ) {
            return Err(fail("pps-m2-final-reply", "expected Ok(()) reply"));
        }

        // Also cover sync_selected_identity_for_submit rejecting stale SUCCESS.
        let mut reply_rx2 = rig
            .agent
            .enqueue_test_prompt("m2-c2", "org.example", "Auth", "", ids);
        let AcceptedConn {
            username: u2a,
            lines: mut l2a,
            writer: mut w2a,
            ..
        } = accept_with_header(&rig.listener, "pps-m2-sub-acc1").await?;
        if u2a != "alice" {
            return Err(fail(
                "pps-m2-sub-u1",
                format!("expected alice, got {u2a:?}"),
            ));
        }
        let a_sub2 = Arc::clone(&rig.agent);
        let sub_task2 =
            tokio::spawn(
                async move { a_sub2.submit("m2-c2", "root", "root-pw2".to_owned()).await },
            );
        wait_eof(&mut l2a, "pps-m2-sub-old-closed").await?;
        let AcceptedConn {
            username: u2b,
            lines: mut l2b,
            writer: mut w2b,
            ..
        } = accept_with_header(&rig.listener, "pps-m2-sub-acc2").await?;
        if u2b != "root" {
            return Err(fail("pps-m2-sub-u2", format!("expected root, got {u2b:?}")));
        }
        let _ = w2a.write_all(b"SUCCESS\n").await;
        let _ = w2a.flush().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        if reply_rx2.try_recv().is_ok() {
            return Err(fail(
                "pps-m2-sub-stale-reply",
                "stale alice SUCCESS resolved submit-switched root prompt",
            ));
        }
        write_wire(
            &mut w2b,
            b"PAM_PROMPT_ECHO_OFF Password: \n",
            "pps-m2-sub-pw",
        )
        .await?;
        let pw2 = tokio::time::timeout(WAIT_TIMEOUT, l2b.next_line())
            .await
            .map_err(|_| fail("pps-m2-sub-pw-read", "timed out reading root-pw2"))?
            .map_err(|e| fail("pps-m2-sub-pw-read", format!("{e}")))?;
        if pw2.as_deref() != Some("root-pw2") {
            return Err(fail("pps-m2-sub-pw-val", format!("got {pw2:?}")));
        }
        write_wire(&mut w2b, b"SUCCESS\n", "pps-m2-sub-ok").await?;
        let out2 = tokio::time::timeout(WAIT_TIMEOUT, sub_task2)
            .await
            .map_err(|_| fail("pps-m2-sub2-timeout", "submit2 timed out"))?
            .map_err(|e| fail("pps-m2-sub2-join", format!("{e}")))?
            .map_err(|e| fail("pps-m2-sub2-err", format!("{e}")))?;
        if out2 != SubmitOutcome::Succeeded
            || !matches!(
                tokio::time::timeout(WAIT_TIMEOUT, reply_rx2).await,
                Ok(Ok(Ok(())))
            )
        {
            return Err(fail(
                "pps-m2-sub2-final",
                format!("unexpected submit2 outcome: {out2:?}"),
            ));
        }
        Ok(())
    })
}

pub(super) fn drop_submit_cancel_probe(
    app: &mut PpsApp,
    from_awaiting_prompt: bool,
) -> Result<(), (String, String)> {
    let rig = TestRig::new(app.rt.handle(), "m3-drop")?;
    app.rt.block_on(async {
        let _rx = rig.agent.enqueue_test_prompt(
            "m3-drop",
            "org.example",
            "Auth",
            "",
            vec![user_id(1000, "alice")],
        );
        let AcceptedConn {
            mut lines,
            mut writer,
            ..
        } = accept_with_header(&rig.listener, "pps-m3-accept").await?;
        if from_awaiting_prompt {
            write_wire(
                &mut writer,
                b"PAM_PROMPT_ECHO_OFF Password: \n",
                "pps-m3-prompt",
            )
            .await?;
            wait_agent_snap(&rig.agent, "pps-m3-await", |s| {
                s.active.as_ref().is_some_and(|p| {
                    p.status == PolkitPromptStatus::AwaitingInput && p.prompt_text.is_some()
                })
            })
            .await?;
        }
        let timed = tokio::time::timeout(
            Duration::from_millis(60),
            rig.agent.submit("m3-drop", "alice", "pw".to_owned()),
        )
        .await;
        if timed.is_ok() {
            return Err(fail(
                "pps-m3-submit-completed",
                format!("expected submit timeout drop, got {timed:?}"),
            ));
        }
        if from_awaiting_prompt {
            let pw = tokio::time::timeout(WAIT_TIMEOUT, lines.next_line())
                .await
                .map_err(|_| fail("pps-m3-pw-read", "timed out reading pw"))?
                .map_err(|e| fail("pps-m3-pw-read", format!("{e}")))?;
            if pw.as_deref() != Some("pw") {
                return Err(fail("pps-m3-pw-val", format!("got {pw:?}")));
            }
        }
        wait_eof(&mut lines, "pps-m3-drop-closed-conn").await?;
        wait_agent_snap(&rig.agent, "pps-m3-drop-reset", |s| {
            s.active.as_ref().is_some_and(|p| {
                !p.session_active
                    && p.status == PolkitPromptStatus::AwaitingInput
                    && p.prompt_text.is_none()
                    && !p.echo_on
            })
        })
        .await?;
        if !rig.agent.restart_session("m3-drop") {
            return Err(fail(
                "pps-m3-restart-after-drop",
                "restart_session returned false after submit drop",
            ));
        }
        let _ = accept_with_header(&rig.listener, "pps-m3-conn2").await?;
        let _ = rig.agent.cancel("m3-drop");
        Ok(())
    })
}

pub(super) fn prompted_info_clear_probe(
    app: &mut PpsApp,
    queued_secret: bool,
    send_prompt: bool,
) -> Result<(), (String, String)> {
    let rig = TestRig::new(app.rt.handle(), "m4-info")?;
    app.rt.block_on(async {
        let _rx = rig.agent.enqueue_test_prompt(
            "m4-info",
            "org.example",
            "Auth",
            "",
            vec![user_id(1000, "alice")],
        );
        let AcceptedConn {
            mut lines,
            mut writer,
            ..
        } = accept_with_header(&rig.listener, "pps-m4-accept").await?;
        let info = if send_prompt {
            "Enter password then OTP"
        } else {
            "Place finger on reader"
        };
        write_wire(
            &mut writer,
            format!("PAM_TEXT_INFO {info}\n").as_bytes(),
            "pps-m4-info",
        )
        .await?;
        wait_agent_snap(&rig.agent, "pps-m4-info-snap", |s| {
            s.active
                .as_ref()
                .is_some_and(|p| p.info_message.as_deref() == Some(info))
        })
        .await?;

        let sub_task = if queued_secret {
            let a_sub = Arc::clone(&rig.agent);
            let task = tokio::spawn(async move {
                a_sub
                    .submit("m4-info", "alice", "wrong-pw".to_owned())
                    .await
            });
            tokio::time::sleep(Duration::from_millis(15)).await;
            Some(task)
        } else {
            None
        };

        if send_prompt {
            write_wire(
                &mut writer,
                b"PAM_PROMPT_ECHO_OFF Password: \n",
                "pps-m4-prompt",
            )
            .await?;
            if queued_secret {
                let pw = tokio::time::timeout(WAIT_TIMEOUT, lines.next_line())
                    .await
                    .map_err(|_| fail("pps-m4-pw-read", "timed out reading queued pw"))?
                    .map_err(|e| fail("pps-m4-pw-read", format!("{e}")))?;
                if pw.as_deref() != Some("wrong-pw") {
                    return Err(fail("pps-m4-pw-val", format!("got {pw:?}")));
                }
            } else {
                wait_agent_snap(&rig.agent, "pps-m4-prompt-snap", |s| {
                    s.active
                        .as_ref()
                        .is_some_and(|p| p.status == PolkitPromptStatus::AwaitingInput)
                })
                .await?;
            }
        }

        write_wire(&mut writer, b"FAILURE\n", "pps-m4-fail").await?;
        if let Some(task) = sub_task {
            let out = tokio::time::timeout(WAIT_TIMEOUT, task)
                .await
                .map_err(|_| fail("pps-m4-sub-timeout", "submit timed out"))?
                .map_err(|e| fail("pps-m4-sub-join", format!("{e}")))?
                .map_err(|e| fail("pps-m4-sub-err", format!("{e}")))?;
            if !matches!(out, SubmitOutcome::Failed(_)) {
                return Err(fail("pps-m4-sub-out", format!("got {out:?}")));
            }
        }

        let expected_info = if send_prompt { None } else { Some(info) };
        wait_agent_snap(&rig.agent, "pps-m4-fail-info-state", |s| {
            s.active.as_ref().is_some_and(|p| {
                matches!(p.status, PolkitPromptStatus::Error(_))
                    && !p.session_active
                    && p.prompt_text.is_none()
                    && !p.echo_on
                    && p.info_message.as_deref() == expected_info
            })
        })
        .await?;
        let _ = rig.agent.cancel("m4-info");
        Ok(())
    })
}

pub(super) fn empty_identities_probe(app: &mut PpsApp) -> Result<(), (String, String)> {
    let rig = TestRig::new(app.rt.handle(), "m5-empty")?;
    app.rt.block_on(async {
        let mut neg_uid = HashMap::new();
        neg_uid.insert("uid".to_owned(), OwnedValue::from(-1i32));
        let parsed = parse_polkit_identities(&[
            ("unix-user".to_owned(), neg_uid),
            ("unix-group".to_owned(), HashMap::new()),
        ]);
        if parsed.len() != 1 || !parsed[0].username.is_empty() {
            return Err(fail(
                "pps-m5-parsed",
                format!("unexpected parsed identities: {parsed:?}"),
            ));
        }

        for (cookie, ids) in [("m5-none", vec![]), ("m5-blank", parsed.clone())] {
            let _rx = rig
                .agent
                .enqueue_test_prompt(cookie, "org.example", "Auth", "", ids);
            if rig.agent.restart_session(cookie) {
                return Err(fail(
                    "pps-m5-restart-allowed",
                    format!("{cookie}: restart_session returned true for empty/blank identity"),
                ));
            }
            if tokio::time::timeout(Duration::from_millis(30), rig.listener.accept())
                .await
                .is_ok()
            {
                return Err(fail(
                    "pps-m5-autostarted",
                    format!("{cookie}: helper auto-started (must never send root)"),
                ));
            }
            let snap = rig.agent.snapshot();
            let active = snap.active.as_ref();
            if !active.is_some_and(|p| p.selected_identity.is_empty() && !p.session_active) {
                return Err(fail(
                    "pps-m5-selected",
                    format!("{cookie}: unexpected prompt state {active:?}"),
                ));
            }
            for user in ["", "root"] {
                let res = rig.agent.submit(cookie, user, "pw".to_owned()).await;
                if !matches!(res, Err(ServiceError::InvalidArgs(_))) {
                    return Err(fail(
                        "pps-m5-submit-accepted",
                        format!("{cookie} user={user:?} got {res:?}"),
                    ));
                }
            }
            if rig.agent.select_identity(cookie, "root") {
                return Err(fail(
                    "pps-m5-select-root",
                    format!("{cookie}: select_identity(root) succeeded"),
                ));
            }
            let _ = rig.agent.cancel(cookie);
        }

        let mut mixed = parsed;
        mixed.push(user_id(1000, "alice"));
        let _rx = rig
            .agent
            .enqueue_test_prompt("m5-mixed", "org.example", "Auth", "", mixed);
        if rig.agent.restart_session("m5-mixed") {
            return Err(fail(
                "pps-m5-mixed-restart",
                "restart_session succeeded while blank identity selected",
            ));
        }
        if tokio::time::timeout(Duration::from_millis(30), rig.listener.accept())
            .await
            .is_ok()
        {
            return Err(fail(
                "pps-m5-mixed-autostart",
                "mixed blank-first prompt auto-started helper",
            ));
        }
        if !rig.agent.select_identity("m5-mixed", "alice") {
            return Err(fail("pps-m5-mixed-alice", "select_identity(alice) failed"));
        }
        let AcceptedConn {
            username: u,
            mut lines,
            ..
        } = accept_with_header(&rig.listener, "pps-m5-alice-acc").await?;
        if u != "alice" {
            return Err(fail(
                "pps-m5-alice-user",
                format!("expected alice, got {u:?}"),
            ));
        }
        if !rig.agent.select_identity("m5-mixed", "") {
            return Err(fail("pps-m5-mixed-clear", "select_identity('') failed"));
        }
        wait_eof(&mut lines, "pps-m5-alice-closed").await?;
        if tokio::time::timeout(Duration::from_millis(25), rig.listener.accept())
            .await
            .is_ok()
        {
            return Err(fail(
                "pps-m5-cleared-restarted",
                "switching back to blank identity opened helper",
            ));
        }
        let _ = rig.agent.cancel("m5-mixed");
        Ok(())
    })
}

pub(super) fn oversized_line_probe(
    app: &mut PpsApp,
    mode: LineProbeMode,
) -> Result<(), (String, String)> {
    let rig = TestRig::new(app.rt.handle(), "l1-line")?;
    app.rt.block_on(async {
        let _rx = rig.agent.enqueue_test_prompt(
            "l1-c",
            "org.example",
            "Auth",
            "",
            vec![user_id(1000, "alice")],
        );
        let AcceptedConn { mut writer, .. } =
            accept_with_header(&rig.listener, "pps-l1-accept").await?;
        match mode {
            LineProbeMode::OverLimitNoNewline => {
                let giant = vec![b'A'; 16 * 1024 + 1];
                let _ = writer.write_all(&giant).await;
                let _ = writer.flush().await;
                wait_line_protocol_error(&rig.agent, None).await?;
            }
            LineProbeMode::OverLimitWithNewline => {
                let mut giant = vec![b'A'; 16 * 1024];
                giant.push(b'\n');
                let _ = writer.write_all(&giant).await;
                let _ = writer.flush().await;
                wait_line_protocol_error(&rig.agent, None).await?;
            }
            LineProbeMode::OverLimitAfterPrompt => {
                write_wire(
                    &mut writer,
                    b"PAM_TEXT_INFO Note\nPAM_PROMPT_ECHO_OFF Password: \n",
                    "pps-l1-pre",
                )
                .await?;
                wait_agent_snap(&rig.agent, "pps-l1-await", |s| {
                    s.active
                        .as_ref()
                        .is_some_and(|p| p.status == PolkitPromptStatus::AwaitingInput)
                })
                .await?;
                let a_sub = Arc::clone(&rig.agent);
                let sub_task =
                    tokio::spawn(
                        async move { a_sub.submit("l1-c", "alice", "pw".to_owned()).await },
                    );
                tokio::time::sleep(Duration::from_millis(15)).await;
                let giant = vec![b'B'; 16 * 1024 + 32];
                let _ = writer.write_all(&giant).await;
                let _ = writer.flush().await;
                let out = tokio::time::timeout(WAIT_TIMEOUT, sub_task)
                    .await
                    .map_err(|_| fail("pps-l1-sub-timeout", "submit timed out"))?
                    .map_err(|e| fail("pps-l1-sub-join", format!("{e}")))?;
                if !matches!(
                    out,
                    Err(ServiceError::Io(ref err)) if err.kind() == ErrorKind::InvalidData
                ) {
                    return Err(fail(
                        "pps-l1-sub-kind",
                        format!("expected Io(InvalidData), got {out:?}"),
                    ));
                }
                wait_line_protocol_error(&rig.agent, Some(None)).await?;
            }
            LineProbeMode::ExactLimit => {
                let prefix = b"PAM_TEXT_INFO ";
                let mut exact = Vec::with_capacity(16 * 1024);
                exact.extend_from_slice(prefix);
                exact.resize(16 * 1024 - 1, b'x');
                exact.push(b'\n');
                write_wire(&mut writer, &exact, "pps-l1-exact").await?;
                let expected = String::from_utf8(exact[prefix.len()..exact.len() - 1].to_vec())
                    .expect("ascii");
                wait_agent_snap(&rig.agent, "pps-l1-exact-snap", |s| {
                    s.active.as_ref().is_some_and(|p| {
                        p.session_active && p.info_message.as_deref() == Some(expected.as_str())
                    })
                })
                .await?;
            }
            LineProbeMode::InvalidUtf8 => {
                let _ = writer.write_all(&[0xff, 0xfe, b'\n']).await;
                let _ = writer.flush().await;
                wait_line_protocol_error(&rig.agent, None).await?;
            }
        }
        let _ = rig.agent.cancel("l1-c");
        Ok(())
    })
}

async fn wait_line_protocol_error(
    agent: &PolkitAgent,
    expected_info: Option<Option<&str>>,
) -> Result<(), (String, String)> {
    wait_agent_snap(agent, "pps-l1-error-state", |s| {
        s.active.as_ref().is_some_and(|p| {
            matches!(p.status, PolkitPromptStatus::Error(_))
                && !p.session_active
                && p.prompt_text.is_none()
                && !p.echo_on
                && expected_info.is_none_or(|exp| p.info_message.as_deref() == exp)
        })
    })
    .await
}
