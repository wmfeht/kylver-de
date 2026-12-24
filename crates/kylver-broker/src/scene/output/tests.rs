// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;
use std::time::Duration;

use kylver_protocol::automation::write_frame;
use kylver_protocol::ipc::broker::scene::HANDSHAKE;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use super::*;

fn sample_output() -> OutputScene {
    OutputScene {
        scope: InspectOutput {
            version: VERSION,
            grant: NonZeroU64::new(7).expect("grant"),
            output: NonZeroU64::new(3).expect("output"),
        },
        structural_revision: 5,
        output_id: 3,
        output_epoch: 11,
        bounds_logical: [0, 0, 1920, 1080],
        usable_bounds_logical: [0, 32, 1920, 1048],
        exclusive_zones: [0, 32, 0, 0],
        scale_120: 120,
        transform: 0,
        active_workspace: 2,
    }
}

async fn serve_raw(
    expected: &Path,
    scope: InspectOutput,
    raw: Vec<u8>,
) -> (Option<OutputWatch>, UnixStream) {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket_path = dir.path().join("scene");
    let listener = UnixListener::bind(&socket_path).expect("listener");
    let trusted = TrustedExecutable::sibling("kylver", Some(expected)).expect("binary");
    let deadline = Instant::now() + HANDSHAKE;
    let client = OutputWatch::open(&socket_path, trusted, scope, deadline);
    let server = async {
        let (mut peer, _) = listener.accept().await.expect("peer");
        let _ = peer.write_all(&raw).await;
        peer
    };
    tokio::join!(client, server)
}

async fn serve_event(expected: &Path, event: Event) -> (Option<OutputWatch>, UnixStream) {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &event, FRAME_BYTES).expect("frame");
    serve_raw(expected, sample_output().scope, bytes).await
}

#[tokio::test]
async fn output_watch_accepts_valid_output_and_revokes_on_epoch_or_frame_change() {
    let exe = std::env::current_exe().expect("binary");
    let expected = sample_output();
    let (watch, mut peer) = serve_event(&exe, Event::Output(expected)).await;
    let watch = watch.expect("valid output watch");
    assert_eq!(watch.current(), Some(&expected));
    assert!(watch.matches_epoch(3, 11));
    assert!(!watch.matches_epoch(3, 12));
    assert!(!watch.matches_epoch(4, 11));

    peer.write_all(b"{\"event\":\"revoked\"}\n")
        .await
        .expect("revoke");
    assert!(watch.current().is_none());
    assert!(!watch.matches_epoch(3, 11));
    watch.revoked().await;
}

#[tokio::test]
async fn output_watch_rejects_invalid_geometry_wrong_scope_and_extra_fields() {
    let exe = std::env::current_exe().expect("binary");
    let mutations: [fn(&mut OutputScene); 9] = [
        |s| s.scope.version += 1,
        |s| s.scope.grant = NonZeroU64::MAX,
        |s| s.scope.output = NonZeroU64::MAX,
        |s| s.structural_revision = 0,
        |s| s.output_id = 0,
        |s| s.output_epoch = 0,
        |s| s.scale_120 = 0,
        |s| s.transform = 8,
        |s| s.exclusive_zones[1] = -1,
    ];
    for mutate in mutations {
        let mut invalid = sample_output();
        mutate(&mut invalid);
        assert!(serve_event(&exe, Event::Output(invalid)).await.0.is_none());
    }

    let mut mismatched = sample_output();
    mismatched.output_id = mismatched.scope.output.get() + 1;
    assert!(!valid_output_scene(&mismatched));
    assert!(
        serve_event(&exe, Event::Output(mismatched))
            .await
            .0
            .is_none()
    );

    let mut outside = sample_output();
    outside.usable_bounds_logical = [0, 0, 1921, 1080];
    assert!(serve_event(&exe, Event::Output(outside)).await.0.is_none());

    let mut zero_bounds = sample_output();
    zero_bounds.bounds_logical[2] = 0;
    assert!(
        serve_event(&exe, Event::Output(zero_bounds))
            .await
            .0
            .is_none()
    );

    let mut extra = serde_json::to_value(Event::Output(sample_output())).expect("json");
    extra["name"] = "DP-1".into();
    let mut raw = serde_json::to_vec(&extra).expect("vec");
    raw.push(b'\n');
    assert!(
        serve_raw(&exe, sample_output().scope, raw)
            .await
            .0
            .is_none()
    );
    assert!(serve_event(&exe, Event::Revoked).await.0.is_none());
}

#[tokio::test]
async fn output_watch_rejects_untrusted_compositor_without_sending_bytes() {
    let (watch, mut peer) =
        serve_event(Path::new("/usr/bin/false"), Event::Output(sample_output())).await;
    assert!(watch.is_none());
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(50), peer.read_to_end(&mut buf)).await;
    assert!(buf.is_empty());
}
