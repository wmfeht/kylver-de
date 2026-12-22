// SPDX-License-Identifier: MIT

mod confinement;
pub(crate) use confinement::Proof;

use std::fs::{DirBuilder, Permissions};
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{MAX_REPLY_BYTES, VERSION, write_frame};
use kylver_protocol::ipc::{bind_listener, verify_peer_uid};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde_json::{Value, json};

use crate::{private_directory, serve_session, session::Session};

pub fn request() -> Value {
    json!({"op":"sandbox.open","id":1,"version":VERSION})
}

pub fn check_owner(owner: &UnixStream) -> io::Result<()> {
    if poll(
        &mut [PollFd::new(owner, PollFlags::IN)],
        Some(&Timespec::default()),
    )? != 0
    {
        return Err(io::ErrorKind::ConnectionAborted.into());
    }
    Ok(())
}

pub fn wait(owner: &UnixStream, peer: &impl AsFd, remaining: Duration) -> io::Result<()> {
    let mut fds = [
        PollFd::new(owner, PollFlags::IN),
        PollFd::new(peer, PollFlags::IN),
    ];
    let timeout = Timespec {
        tv_sec: remaining.as_secs() as _,
        tv_nsec: remaining.subsec_nanos().into(),
    };
    if poll(&mut fds, Some(&timeout))? == 0 {
        return Err(io::ErrorKind::TimedOut.into());
    }
    if !fds[0].revents().is_empty() {
        return Err(io::ErrorKind::ConnectionAborted.into());
    }
    Ok(())
}

pub fn mint(mut owner: &UnixStream, deadline: Instant) -> Result<()> {
    let runtime = owner
        .local_addr()?
        .as_pathname()
        .and_then(|p| p.parent())
        .context("broker directory")?
        .join("kylver-agent");
    if let Err(error) = DirBuilder::new().mode(0o700).create(&runtime)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error.into());
    }
    private_directory(&runtime)?;
    let dir = tempfile::Builder::new()
        .prefix("agent")
        .rand_bytes(20)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(runtime)?;
    private_directory(dir.path())?;
    let id = dir
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .context("session id")?
        .to_owned();
    let socket = dir.path().join("broker.sock");
    let listener = bind_listener(&socket)?;
    let launcher = confinement::Launcher::verify(owner, &socket);
    listener.set_nonblocking(true)?;
    let reply = json!({"id":1,"ok":true,"version":VERSION,"session":id});
    write_frame(&mut owner, &reply, MAX_REPLY_BYTES)?;
    wait(
        owner,
        &listener,
        deadline.saturating_duration_since(Instant::now()),
    )?;
    let (client, _) = listener.accept()?;
    drop(listener);
    verify_peer_uid(&client)?;
    let proof = launcher.and_then(|trusted| trusted.identify(&client));
    dir.close()?;
    ensure!(Instant::now() < deadline, "expired session");
    serve_session(
        &client,
        deadline,
        Session::reserved(deadline, id, proof),
        Some(owner),
    )
}
