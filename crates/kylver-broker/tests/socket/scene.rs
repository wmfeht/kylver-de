// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixListener;

use kylver_protocol::ipc::broker::scene::{FRAME_BYTES, path, receive_request};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::sockopt::socket_peercred;

use super::*;

pub(super) fn start(flag: &str) -> (Broker, UnixListener) {
    let directory = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .expect("runtime");
    let binary = directory.path().join("kylver-broker");
    fs::copy(BIN, &binary).expect("broker copy");
    symlink(
        std::env::current_exe().expect("test executable"),
        directory.path().join("kylver"),
    )
    .expect("mock compositor");
    let control = directory.path().join("control.sock");
    let scene = UnixListener::bind(path(&control)).expect("scene");
    let child = Command::new(binary)
        .arg(flag)
        .env("XDG_RUNTIME_DIR", directory.path())
        .env("KYLVER_SOCKET", control)
        .spawn()
        .expect("start broker");
    (Broker { child, directory }, scene)
}

pub(super) fn ready(fd: &impl std::os::fd::AsFd) {
    let timeout = Timespec::try_from(Duration::from_secs(2)).expect("timeout");
    assert_eq!(
        poll(&mut [PollFd::new(fd, PollFlags::IN)], Some(&timeout)),
        Ok(1)
    );
}

pub(super) fn begin<T: serde::de::DeserializeOwned>(
    opening: Value,
    broker: &Broker,
    scene: &UnixListener,
) -> (Client, UnixStream, T) {
    let mut client = broker.connect();
    let hello = client.request(json!({"id":1,"op":"hello","version":1,"request":["inspect"]}));
    assert_eq!(hello["granted"], json!([]));
    write_frame(client.0.get_mut(), &opening, MAX_REQUEST_BYTES).expect("inspect");
    ready(scene);
    let (peer, _) = scene.accept().expect("broker connection");
    let mut bytes = [0; FRAME_BYTES];
    ready(&peer);
    let (n, fd) = receive_request(&peer, &mut bytes).expect("consent");
    let request = read_frame::<T>(&mut &bytes[..n], FRAME_BYTES)
        .expect("frame")
        .expect("request");
    assert_eq!(
        socket_peercred(fd.expect("client")).expect("identity").pid,
        rustix::process::getpid()
    );
    (client, peer, request)
}
