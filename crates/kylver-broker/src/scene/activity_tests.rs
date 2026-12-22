// SPDX-License-Identifier: MIT

use super::*;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixListener;

fn trusted() -> TrustedExecutable {
    let binary = std::env::current_exe().expect("binary");
    TrustedExecutable::sibling("kylver", Some(&binary)).expect("trusted compositor")
}

fn presented(activity: NonZeroU64) -> Vec<u8> {
    format!("{{\"event\":\"presented\",\"activity\":{activity}}}\n").into_bytes()
}

async fn sample(
    response: impl FnOnce(NonZeroU64) -> Vec<u8>,
) -> (Option<ActivityWatch>, UnixStream) {
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("scene");
    let socket = UnixListener::bind(&path).expect("listener");
    let client = ActivityWatch::open(&path, trusted(), Instant::now() + HANDSHAKE);
    let server = async {
        let (mut peer, _) = socket.accept().await.expect("peer");
        let mut frame = Vec::new();
        BufReader::new(&mut peer)
            .read_until(b'\n', &mut frame)
            .await
            .expect("request");
        let request = read_frame::<ShowActivity>(&mut frame.as_slice(), FRAME_BYTES)
            .expect("valid request")
            .expect("complete request");
        assert_eq!(request.version, VERSION);
        let bytes = response(request.activity);
        peer.write_all(&bytes).await.expect("response");
        peer
    };
    tokio::join!(client, server)
}

#[tokio::test]
async fn broker_scene_activity_requires_the_current_presentation() {
    let mut previous = None;
    let (watch, peer) = sample(|id| {
        previous = Some(id);
        presented(id)
    })
    .await;
    let mut watch = watch.expect("matching receipt");
    assert!(watch.current());
    drop(peer);
    watch.revoked().await;
    assert!(!watch.current());
    let stale = previous.expect("previous activity id");
    assert!(sample(|_| presented(stale)).await.0.is_none());
}

#[tokio::test]
async fn broker_scene_activity_rejects_extra_or_malformed_data() {
    for reply in [
        "{\"event\":\"revoked\"}\n",
        "{\"event\":\"presented\",\"activity\":0}\n",
        "{\"event\":\"presented\"}\n",
        "malformed\n",
    ] {
        assert!(sample(|_| reply.as_bytes().to_vec()).await.0.is_none());
    }
    assert!(
        sample(|id| [presented(id), vec![b'x']].concat())
            .await
            .0
            .is_none()
    );
    assert!(sample(|_| vec![b'x'; FRAME_BYTES]).await.0.is_none());
    assert!(
        sample(|id| {
            format!("{{\"event\":\"presented\",\"activity\":{id},\"panel\":1}}\n").into_bytes()
        })
        .await
        .0
        .is_none()
    );
}

#[tokio::test]
async fn broker_scene_activity_revocation_stays_revoked_after_a_single_byte() {
    let (watch, mut peer) = sample(presented).await;
    let mut watch = watch.expect("matching receipt");
    let revoke = async {
        tokio::task::yield_now().await;
        peer.write_all(b"x").await.expect("unexpected byte");
    };
    tokio::join!(watch.revoked(), revoke);
    assert!(!watch.current());
}

#[tokio::test]
async fn broker_scene_activity_honors_deadlines_before_and_after_presentation() {
    let dir = tempfile::tempdir().expect("directory");
    let path = dir.path().join("scene");
    let _socket = UnixListener::bind(&path).expect("listener");
    let deadline = Instant::now() + Duration::from_millis(50);
    assert!(
        ActivityWatch::open(&path, trusted(), deadline)
            .await
            .is_none()
    );
    assert!(Instant::now() >= deadline);

    let (watch, _peer) = sample(presented).await;
    let mut watch = watch.expect("matching receipt");
    watch.0.as_mut().expect("channel").deadline = Instant::now() + Duration::from_millis(50);
    watch.revoked().await;
    assert!(!watch.current());
}
