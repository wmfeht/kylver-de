// SPDX-License-Identifier: MIT

mod private_pipewire;

use std::os::unix::fs::PermissionsExt;

use super::super::tests::fixture;
use super::*;

const OWNER: &str = ":1.7";

fn approve(prompt: ConsentPrompt) -> bool {
    prompt.answer(true);
    true
}

fn caller() -> (Caller, UnixStream) {
    let (socket, other) = UnixStream::pair().expect("socket");
    let broker = Peer::client(&socket).expect("broker");
    let client = Peer::client(&socket).expect("client");
    (
        Caller {
            broker,
            client,
            socket,
        },
        other,
    )
}

fn watch() -> (BrokerWatch, oneshot::Receiver<()>) {
    let (alive, done) = oneshot::channel();
    (
        BrokerWatch {
            owner: OWNER.to_owned(),
            alive,
        },
        done,
    )
}

async fn begin(service: &AgentConsentService) -> (u64, (UnixStream, oneshot::Receiver<()>)) {
    let (watch, done) = watch();
    let (caller, peer) = caller();
    let ticket = service
        .begin_audio(watch, "test".into(), caller)
        .await
        .expect("decision");
    (ticket, (peer, done))
}

fn dump(dir: &tempfile::TempDir, prefix: &str) -> PipeWireService {
    let script = dir.path().join("pw-dump");
    let body = r#"#!/bin/sh
# SPDX-License-Identifier: MIT
PREFIX
cat <<'EOF_DUMP'
[
    {"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},
     "metadata":[{"subject":0,"key":"default.audio.sink","value":{"name":"speaker"}}]},
    {"id":4,"type":"PipeWire:Interface:Node","info":{
     "props":{"node.name":"speaker","media.class":"Audio/Sink"},
     "params":{"Props":[{"mute":true,"channelVolumes":[0.125,0.125]}]}}}
]
EOF_DUMP"#;
    std::fs::write(&script, body.replace("PREFIX", prefix)).expect("write script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).expect("permissions");
    PipeWireService::offline_with_programs(script.to_string_lossy(), "/nonexistent")
}

#[test]
fn one_authorized_sender_gets_a_single_current_observation() {
    let dir = tempfile::tempdir().expect("directory");
    let pw = dump(&dir, "");
    let (hub, service) = fixture(approve);
    hub.runtime_handle().block_on(async {
        let (ticket, _peer) = begin(&service).await;
        assert_ne!(ticket, 0);
        assert!(service.read_audio(":1.9", ticket, &pw).await.is_err());
        assert!(service.read_audio(OWNER, 0, &pw).await.is_err());
        assert_eq!(
            service
                .read_audio(OWNER, ticket, &pw)
                .await
                .expect("mute and volume"),
            (true, 50)
        );
        assert!(service.read_audio(OWNER, ticket, &pw).await.is_err());
        assert!(!pw.snapshot().available);
    });
}

#[test]
fn denial_disconnect_replacement_and_lock_revoke_tickets() {
    let (hub, denied) = fixture(|prompt| {
        prompt.answer(false);
        true
    });
    assert_eq!(hub.runtime_handle().block_on(begin(&denied)).0, 0);
    let dir = tempfile::tempdir().expect("directory");
    let pw = dump(&dir, "");
    let (hub, service) = fixture(approve);
    hub.runtime_handle().block_on(async {
        let (ticket, (_client, bus)) = begin(&service).await;
        drop(bus);
        assert!(service.read_audio(OWNER, ticket, &pw).await.is_err());
        let (ticket, (peer, _bus)) = begin(&service).await;
        drop(peer);
        assert!(service.read_audio(OWNER, ticket, &pw).await.is_err());
        let (old, _peer) = begin(&service).await;
        let (current, _next) = begin(&service).await;
        assert!(service.read_audio(OWNER, old, &pw).await.is_err());
        service.revocations.fetch_add(1, Ordering::Release);
        assert!(service.read_audio(OWNER, current, &pw).await.is_err());
        let (ticket, _last) = begin(&service).await;
        let mut snap = hub.snapshot().compositor.raw().clone();
        snap.locked = true;
        hub.update_compositor_snapshot(snap);
        assert!(service.read_audio(OWNER, ticket, &pw).await.is_err());
    });
}

#[test]
fn failed_or_cancelled_reads_are_spent_and_never_use_cached_values() {
    let dir = tempfile::tempdir().expect("directory");
    let missing = dump(&dir, "exit 1");
    let (hub, service) = fixture(approve);
    hub.runtime_handle().block_on(async {
        let (ticket, _peer) = begin(&service).await;
        assert!(service.read_audio(OWNER, ticket, &missing).await.is_err());
        let pw = dump(&dir, "");
        assert!(service.read_audio(OWNER, ticket, &pw).await.is_err());
        let (ticket, _next) = begin(&service).await;
        let slow = dump(&dir, "sleep 1");
        let (result, ()) = tokio::join!(biased;
            service.read_audio(OWNER, ticket, &slow),
            async { service.revocations.fetch_add(1, Ordering::Release); }
        );
        assert!(result.is_err());
        assert!(service.read_audio(OWNER, ticket, &pw).await.is_err());
    });
}

#[test]
fn expired_ticket_closes_the_held_socket() {
    let (hub, service) = fixture(approve);
    hub.runtime_handle().block_on(async {
        let (caller, peer) = caller();
        let (watch, _bus) = watch();
        service
            .tickets
            .issue(
                Ticket {
                    id: 9,
                    watch,
                    epoch: 0,
                    caller,
                    until: Instant::now(),
                },
                Arc::clone(&service.revocations),
            )
            .expect("ticket");
        tokio::time::timeout(Duration::from_secs(1), async {
            while connected(&peer) {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("peer closed");
        assert!(service.tickets.consume(OWNER, 9).is_err());
    });
}

#[test]
fn audio_demo_only_extends_the_private_rehearsal_ticket() {
    assert_eq!(ticket_lifetime(false), Duration::from_secs(3));
    assert_eq!(ticket_lifetime(true), Duration::from_secs(8));
}
