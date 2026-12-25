// SPDX-License-Identifier: MIT

use super::*;
use crate::consent::panel::{PanelPrompt, PanelSession, PanelStop, PendingPanel};
use std::io::Write;
use std::os::unix::net::{UnixListener as Listener, UnixStream as Socket};

pub(super) fn pair() -> (Socket, Socket) {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("client");
    let listener = Listener::bind(&path).expect("listener");
    let client = Socket::connect(&path).expect("connect");
    (client, listener.accept().expect("accept").0)
}

fn begin(ttl: Duration) -> (Socket, PendingPanel, PanelPrompt) {
    let (client, accepted) = pair();
    let (pending, prompt) = PendingPanel::begin(
        accepted,
        scene().scope,
        scene().shell_generation,
        Instant::now() + ttl,
    )
    .expect("pending");
    assert_eq!(prompt.scope, scene().scope);
    assert_eq!(prompt.shell_generation, scene().shell_generation);
    (client, pending, prompt)
}

fn answer(prompt: PanelPrompt, bytes: &[u8]) {
    Socket::from(prompt.decision)
        .write_all(bytes)
        .expect("choice");
}

#[test]
fn rejects_unnamed_disconnected_or_invalid_requests() {
    let start = |socket, scope, generation| {
        PendingPanel::begin(socket, scope, generation, Instant::now() + TTL)
    };
    let (_client, unnamed) = Socket::pair().expect("pair");
    let scope = scene().scope;
    assert!(start(unnamed, scope, 2).is_none());
    let (client, server) = pair();
    assert!(start(server.try_clone().expect("clone"), scope, 0).is_none());
    assert!(
        start(
            server.try_clone().expect("clone"),
            InspectPanel {
                version: 0,
                ..scope
            },
            2
        )
        .is_none()
    );
    client.shutdown(std::net::Shutdown::Both).expect("close");
    assert!(start(server, scope, 2).is_none());
}

#[tokio::test]
async fn requires_exactly_one_affirmative_byte_before_expiry() {
    for choice in [&[][..], &[0], &[2], &[1, 1], &[1, 0]] {
        let (_client, pending, prompt) = begin(TTL);
        answer(prompt, choice);
        assert!(pending.approve().await.is_none());
    }
    let (_client, pending, prompt) = begin(Duration::from_millis(80));
    let mut sender = Socket::from(prompt.decision);
    sender.write_all(&[1]).expect("choice");
    assert!(pending.approve().await.is_none());
}

#[tokio::test]
async fn stop_or_disconnect_ends_prompt_without_a_reply() {
    for disconnect in [true, false] {
        let (client, pending, _prompt) = begin(TTL);
        let stop = pending.stop_handle();
        let cancel = async {
            if disconnect {
                client.shutdown(std::net::Shutdown::Both).expect("close");
            } else {
                stop.stop();
            }
        };
        let (approval, ()) = tokio::join!(biased; tokio::time::timeout(Duration::from_secs(1), pending.approve()), cancel);
        let approval = approval.expect("prompt interrupted");
        assert!(approval.is_none());
    }
}

#[tokio::test]
async fn stop_interrupts_the_observation_handshake() {
    let (_client, pending, prompt) = begin(TTL);
    let stop = pending.stop_handle();
    answer(prompt, &[1]);
    let approved = pending.approve().await.expect("approved");
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("scene");
    let listener = UnixListener::bind(&path).expect("listener");
    let cancel = async {
        let (mut peer, _) = listener.accept().await.expect("accept");
        let mut request = Vec::new();
        BufReader::new(&mut peer)
            .read_until(b'\n', &mut request)
            .await
            .expect("request");
        assert!(!request.is_empty());
        stop.stop();
        peer
    };
    let (session, _peer) = tokio::time::timeout(Duration::from_millis(750), async {
        tokio::join!(approved.open(&path, trusted()), cancel)
    })
    .await
    .expect("interrupted");
    assert!(session.is_none());
}

async fn open(ttl: Duration) -> (Socket, PanelStop, PanelSession, UnixStream) {
    let (client, pending, prompt) = begin(ttl);
    let stop = pending.stop_handle();
    answer(prompt, &[1]);
    let approved = pending.approve().await.expect("approved");
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("scene");
    let listener = UnixListener::bind(&path).expect("listener");
    let bytes = observation(|_| {});
    let (session, peer) = tokio::time::timeout(TTL, async {
        tokio::join!(
            approved.open(&path, trusted()),
            serve_observation(listener, &bytes, false)
        )
    })
    .await
    .expect("handshake");
    (client, stop, session.expect("session"), peer)
}

fn request(mut input: Value) -> Request {
    input["id"] = json!(1);
    serde_json::from_value(input).expect("request")
}

#[tokio::test]
async fn eight_reads_only_on_the_approved_panel() {
    let (_client, _stop, mut session, _peer) = open(TTL).await;
    let inspect = json!({"op":"ui.inspect","scope":session.surface()});
    for _ in 0..8 {
        assert!(
            session
                .query(request(inspect.clone()))
                .await
                .expect("read")
                .ok
        );
    }
    assert!(matches!(
        session.query(request(inspect)).await,
        Err(ErrorCode::Denied)
    ));
}

#[tokio::test]
async fn rejects_other_sessions_audio_actions_and_screenshots() {
    let (_client, _stop, mut session, _peer) = open(TTL).await;
    let (_other_client, _other_stop, other, _other_peer) = open(TTL).await;
    for input in [
        json!({"op":"ui.inspect","scope":other.surface()}),
        json!({"op":"ui.inspect","scope":"audio.default_output"}),
        json!({"op":"ui.screenshot","scope":session.surface(),"delivery":"inline"}),
        json!({"op":"ui.act","request_id":"x","ref":"b1","action":"click"}),
    ] {
        assert!(matches!(
            session.query(request(input)).await,
            Err(ErrorCode::Denied | ErrorCode::Unsupported)
        ));
    }
}

#[tokio::test]
async fn stop_disconnect_and_expiry_interrupt_wait_and_prevent_further_reads() {
    for reason in ["stop", "disconnect", "expire"] {
        let ttl = if reason == "expire" {
            Duration::from_millis(250)
        } else {
            TTL
        };
        let (client, stop, mut session, _peer) = open(ttl).await;
        let wait =
            request(json!({"op":"ui.wait","until":{"surface":session.surface(),"stable_ms":1500}}));
        let cancel = async {
            match reason {
                "stop" => stop.stop(),
                "disconnect" => client.shutdown(std::net::Shutdown::Both).expect("close"),
                _ => {}
            }
        };
        let (result, ()) = tokio::join!(biased; session.query(wait), cancel);
        assert!(matches!(result, Err(ErrorCode::Revoked)));
        let inspect = request(json!({"op":"ui.inspect","scope":session.surface()}));
        assert!(matches!(
            session.query(inspect).await,
            Err(ErrorCode::Revoked)
        ));
    }
}
