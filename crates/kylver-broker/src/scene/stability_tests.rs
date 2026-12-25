// SPDX-License-Identifier: MIT

use super::tests::{sample, scene};
use super::*;
use crate::grants::{Access, Caller, Grants, Permit, Revocation, Target};
use kylver_protocol::automation::{Capability, Isolation};
use std::num::NonZeroU32;

const SHORT: Duration = Duration::from_millis(5);

async fn watch(panel: PanelScene) -> (SceneWatch, UnixStream) {
    let binary = std::env::current_exe().expect("binary");
    let (watch, peer) = sample(&binary, Event::Panel(panel)).await;
    (watch.expect("watch"), peer)
}

fn grant(ttl: Duration) -> (Grants, Permit) {
    let caller = Caller {
        uid: 1000,
        pid: NonZeroU32::MIN,
        process_generation: 1,
        session: "test".into(),
        isolation: Isolation::Sandboxed,
    };
    let access = Access {
        capability: Capability::Inspect,
        target: Target::Surface("s2".into()),
        generation: scene().shell_generation,
    };
    let now = Instant::now();
    let mut grants = Grants::new(caller.clone(), now + ttl).expect("session");
    let consent = grants
        .request(&caller, access.clone(), 1, now + ttl, now)
        .expect("consent");
    grants
        .resolve(&caller, consent, true, now)
        .expect("approved");
    let permit = grants.acquire(&caller, &access, now).expect("permit");
    (grants, permit)
}

#[tokio::test]
async fn broker_scene_wait_requires_a_committed_frame_and_a_bounded_interval() {
    let (mut live, _peer) = watch(scene()).await;
    let (_grants, permit) = grant(HANDSHAKE);
    let cancellation = permit.cancellation();
    let excessive = Duration::from_millis(Limits::default().max_wait_ms + 1);
    for (stable, timeout) in [
        (Duration::ZERO, HANDSHAKE),
        (SHORT, Duration::ZERO),
        (HANDSHAKE, SHORT),
        (SHORT, excessive),
    ] {
        assert_eq!(
            live.wait_stable(stable, timeout, cancellation).await,
            Err(ErrorCode::InvalidArgument)
        );
    }
    for last_frame_seq in [None, Some(0)] {
        let (mut invalid, _peer) = watch(PanelScene {
            last_frame_seq,
            ..scene()
        })
        .await;
        assert_eq!(
            invalid.wait_stable(SHORT, HANDSHAKE, cancellation).await,
            Err(ErrorCode::StaleFrame)
        );
    }
    let start = Instant::now();
    live.wait_stable(SHORT, HANDSHAKE, cancellation)
        .await
        .expect("stable");
    assert!(start.elapsed() >= SHORT);
    assert_eq!(live.current(), Some(&scene()));
    live.wait_stable(SHORT, SHORT, cancellation)
        .await
        .expect("shared deadline");
}

#[tokio::test]
async fn broker_scene_wait_rechecks_deadline_after_a_delayed_wakeup() {
    let (mut live, _peer) = watch(scene()).await;
    let (_grants, permit) = grant(HANDSHAKE);
    let wait = live.wait_stable(SHORT, SHORT * 2, permit.cancellation());
    tokio::pin!(wait);
    tokio::select! {
        biased;
        result = &mut wait => panic!("premature completion: {result:?}"),
        () = std::future::ready(()) => {}
    }
    tokio::time::sleep(SHORT * 3).await;
    assert_eq!(wait.await, Err(ErrorCode::Timeout));
}

#[tokio::test]
async fn broker_scene_wait_cannot_resume_after_a_byte_or_disconnect() {
    for send in [true, false] {
        let (mut live, mut peer) = watch(scene()).await;
        let (_grants, permit) = grant(HANDSHAKE);
        let wait = live.wait_stable(HANDSHAKE, HANDSHAKE, permit.cancellation());
        let interrupt = async {
            if send {
                peer.write_all(b"!").await.expect("byte");
            } else {
                peer.shutdown().await.expect("shutdown");
            }
        };
        let (result, ()) = tokio::join!(biased; wait, interrupt);
        assert_eq!(result, Err(ErrorCode::Revoked));
        assert!(live.current().is_none());
        assert_eq!(
            live.wait_stable(SHORT, HANDSHAKE, permit.cancellation())
                .await,
            Err(ErrorCode::Revoked)
        );
    }
}

#[tokio::test]
async fn broker_scene_wait_stops_on_revocation_or_expiry() {
    let (mut live, _peer) = watch(scene()).await;
    let (mut grants, permit) = grant(HANDSHAKE);
    let wait = live.wait_stable(HANDSHAKE, HANDSHAKE, permit.cancellation());
    let (result, ()) = tokio::join!(biased; wait, async { grants.revoke(Revocation::Stop) });
    assert_eq!(result, Err(ErrorCode::Revoked));
    assert!(live.current().is_some());

    let (_grants, permit) = grant(SHORT);
    assert_eq!(
        live.wait_stable(HANDSHAKE, HANDSHAKE, permit.cancellation())
            .await,
        Err(ErrorCode::Revoked)
    );
    assert!(live.current().is_some());

    let (_grants, permit) = grant(HANDSHAKE);
    live.channel.deadline = Instant::now() + SHORT;
    assert_eq!(
        live.wait_stable(HANDSHAKE, HANDSHAKE, permit.cancellation())
            .await,
        Err(ErrorCode::Revoked)
    );
    assert!(live.current().is_none());
}
