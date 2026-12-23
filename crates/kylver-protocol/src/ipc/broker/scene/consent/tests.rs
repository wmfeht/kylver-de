// SPDX-License-Identifier: MIT

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};

use rustix::io::{FdFlags, fcntl_getfd};

use super::*;
use crate::automation::read_frame;
use crate::ipc::broker::scene::{InspectPanel, ShowActivity};

const CONSENT: ConsentBar = ConsentBar {
    version: VERSION,
    status_bar: NonZeroU64::MIN,
};

fn client_pair() -> (UnixStream, UnixStream) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("broker");
    let listener = UnixListener::bind(&path).expect("bind");
    let client = UnixStream::connect(path).expect("connect");
    let (accepted, _) = listener.accept().expect("accept");
    (client, accepted)
}

#[test]
fn consent_keeps_the_named_caller_across_a_short_read() {
    let (tx, rx) = UnixStream::pair().expect("socketpair");
    let (mut caller, accepted) = client_pair();
    let address = accepted.local_addr().expect("address");
    let credentials = sockopt::socket_peercred(&accepted).expect("credentials");
    send_consent(&tx, CONSENT, accepted.as_fd()).expect("send");
    drop(accepted);

    let mut bytes = [0; FRAME_BYTES];
    let (first, endpoint) = receive_request(&rx, &mut bytes[..1]).expect("prefix");
    assert_eq!(first, 1);
    let (rest, extra) = receive_request(&rx, &mut bytes[first..]).expect("body");
    assert!(extra.is_none());
    let frame = &bytes[..first + rest];
    assert_eq!(frame, b"{\"version\":1,\"status_bar\":1}\n");
    assert_eq!(
        read_frame(&mut &frame[..], FRAME_BYTES).expect("consent"),
        Some(CONSENT)
    );
    assert!(read_frame::<ShowActivity>(&mut &frame[..], FRAME_BYTES).is_err());
    assert!(read_frame::<InspectPanel>(&mut &frame[..], FRAME_BYTES).is_err());

    let mut forwarded = UnixStream::from(endpoint.expect("descriptor"));
    assert_eq!(sockopt::socket_peercred(&forwarded), Ok(credentials));
    assert_eq!(
        forwarded.local_addr().expect("name").as_pathname(),
        address.as_pathname()
    );
    assert!(
        fcntl_getfd(&forwarded)
            .expect("flags")
            .contains(FdFlags::CLOEXEC)
    );
    caller.write_all(b"original").expect("write");
    let mut data = [0; 8];
    forwarded.read_exact(&mut data).expect("read");
    assert_eq!(&data, b"original");
}

#[test]
fn ordinary_frames_are_nonblocking_and_carry_no_descriptor() {
    let (mut tx, rx) = UnixStream::pair().expect("socketpair");
    let mut bytes = [0; FRAME_BYTES];
    assert_eq!(
        receive_request(&rx, &mut bytes).expect_err("idle").kind(),
        ErrorKind::WouldBlock
    );
    let activity = ShowActivity {
        version: VERSION,
        activity: NonZeroU64::MIN,
    };
    write_frame(&mut tx, &activity, FRAME_BYTES).expect("send");
    let (count, fd) = receive_request(&rx, &mut bytes).expect("activity");
    assert!(fd.is_none());
    assert_eq!(
        read_frame(&mut &bytes[..count], FRAME_BYTES).expect("frame"),
        Some(activity)
    );
    drop(tx);
    let (count, fd) = receive_request(&rx, &mut bytes).expect("EOF");
    assert_eq!(count, 0);
    assert!(fd.is_none());
}

fn send_rights(tx: &UnixStream, fds: &[BorrowedFd<'_>]) {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    assert!(control.push(SendAncillaryMessage::ScmRights(fds)));
    sendmsg(tx, &[IoSlice::new(b"x")], &mut control, SendFlags::DONTWAIT).expect("rights");
}

#[test]
fn duplicate_or_truncated_descriptors_are_closed() {
    for count in [2, 8] {
        let (tx, rx) = UnixStream::pair().expect("socketpair");
        let (mut caller, accepted) = client_pair();
        send_rights(&tx, &vec![accepted.as_fd(); count]);
        drop(accepted);
        let error = receive_request(&rx, &mut [0; FRAME_BYTES]).expect_err("invalid rights");
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        caller.set_nonblocking(true).expect("nonblocking");
        assert_eq!(caller.read(&mut [0]).expect("all copies dropped"), 0);
    }
}

#[test]
fn rejects_unexpected_ancillary_data_and_unnamed_clients() {
    let (mut tx, rx) = UnixStream::pair().expect("socketpair");
    assert!(send_consent(&tx, CONSENT, rx.as_fd()).is_err());
    send_rights(&tx, &[tx.as_fd()]);
    assert!(receive_request(&rx, &mut [0; FRAME_BYTES]).is_err());
    sockopt::set_socket_passcred(&rx, true).expect("credentials");
    tx.write_all(b"x").expect("send");
    assert!(receive_request(&rx, &mut [0; FRAME_BYTES]).is_err());
}

#[test]
fn rejects_ambiguous_or_malformed_consent_frames() {
    for bytes in [
        "{\"version\":1,\"status_bar\":0}\n",
        "{\"version\":1,\"status_bar\":1,\"panel\":1}\n",
        "{\"version\":1,\"status_bar\":1,\"status_bar\":2}\n",
    ] {
        assert!(read_frame::<ConsentBar>(&mut bytes.as_bytes(), FRAME_BYTES).is_err());
    }
}

#[test]
fn focused_window_consent_is_distinct_from_bar_and_inspection_requests() {
    let (tx, rx) = UnixStream::pair().expect("socketpair");
    let (_caller, accepted) = client_pair();
    let request = ConsentWindow {
        version: VERSION,
        focused_window: NonZeroU64::MIN,
    };
    send_window_consent(&tx, request, accepted.as_fd()).expect("request");
    let mut bytes = [0; FRAME_BYTES];
    let (n, client) = receive_request(&rx, &mut bytes).expect("read");
    assert!(client.is_some());
    assert_eq!(
        read_frame(&mut &bytes[..n], FRAME_BYTES).expect("window"),
        Some(request)
    );
    assert!(read_frame::<ConsentBar>(&mut &bytes[..n], FRAME_BYTES).is_err());
    assert!(read_frame::<super::super::InspectWindow>(&mut &bytes[..n], FRAME_BYTES).is_err());
    for frame in [
        r#"{"version":1,"focused_window":0}"#,
        r#"{"version":1,"focused_window":1,"window":1}"#,
        r#"{"version":1,"focused_window":1,"status_bar":2}"#,
    ] {
        assert!(serde_json::from_str::<ConsentWindow>(frame).is_err());
    }
}
