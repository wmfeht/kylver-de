// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::broker::TrustedExecutable;

use super::{LiveClientError, LiveCompositorClient, WaitSettledParams};

fn client_pair() -> (LiveCompositorClient, UnixStream) {
    let (client_stream, peer) = UnixStream::pair().expect("pair");
    client_stream.set_nonblocking(true).expect("nonblocking");
    let exe = std::env::current_exe().expect("exe");
    let compositor = TrustedExecutable::sibling("kylver", Some(&exe)).expect("trusted");
    let client = LiveCompositorClient {
        stream: client_stream,
        compositor,
        grant: NonZeroU64::MIN,
        buffer: Vec::new(),
        pending_fd: None,
        revoked_reason: None,
        late_settled: 0,
    };
    (client, peer)
}

#[test]
fn non_wait_timeout_revokes_compositor_stream() {
    let (mut client, _peer) = client_pair();
    let err = client
        .snapshot(Instant::now() + Duration::from_millis(25))
        .expect_err("snapshot must time out");
    assert_eq!(err, LiveClientError::Revoked("request_timeout".into()));
    assert_eq!(client.poll_revoked(), Some("request_timeout".into()));
}

#[test]
fn overlapping_wait_settled_with_undrained_late_reply_revokes() {
    let (mut client, _peer) = client_pair();
    let params = WaitSettledParams {
        window_id: None,
        stable_ms: 10,
        timeout_ms: 10,
    };
    let err = client
        .wait_settled(params, Instant::now() + Duration::from_secs(3))
        .expect_err("wait timeout expected");
    assert_eq!(err, LiveClientError::Timeout);
    assert_eq!(client.poll_revoked(), None);

    let overlap_params = WaitSettledParams {
        window_id: None,
        stable_ms: 20,
        timeout_ms: 30,
    };
    let overlap_err = client
        .wait_settled(overlap_params, Instant::now() + Duration::from_secs(2))
        .expect_err("overlapping wait must fail");
    assert_eq!(
        overlap_err,
        LiveClientError::Revoked("overlapping_wait_settled".into())
    );
    assert_eq!(
        client.poll_revoked(),
        Some("overlapping_wait_settled".into())
    );
}
