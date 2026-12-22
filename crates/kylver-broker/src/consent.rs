// SPDX-License-Identifier: MIT

use std::future::poll_fn;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{SocketType, sockopt};
use rustix::process::{Pid, PidfdFlags, geteuid, pidfd_open};
use tokio::time::{sleep, timeout_at};
use zbus::{
    Address, Connection, address::Transport, connection::Builder, export::futures_core::Stream,
    fdo::DBusProxy, names::OwnedUniqueName, zvariant::Fd,
};

const NAME: &str = "org.kylver.Shell.AgentConsent";
const PATH: &str = "/org/kylver/Shell/AgentConsent";
const PROMPT_LIMIT: Duration = Duration::from_secs(15);

struct Peer {
    process: OwnedFd,
    proc_exe: PathBuf,
    executable: PathBuf,
    identity: (u64, u64),
}

fn quiet(fd: &impl AsFd, events: PollFlags) -> bool {
    matches!(
        poll(&mut [PollFd::new(fd, events)], Some(&Timespec::default())),
        Ok(0)
    )
}

impl Peer {
    fn pin(pid: Pid, uid: u32, process: Option<OwnedFd>) -> Option<Self> {
        if uid != geteuid().as_raw() || pid.as_raw_pid() <= 0 {
            return None;
        }
        let process = match process {
            Some(fd) => fd,
            None => pidfd_open(pid, PidfdFlags::NONBLOCK).ok()?,
        };
        let proc_exe = PathBuf::from(format!("/proc/{}/exe", pid.as_raw_pid()));
        let executable = std::fs::read_link(&proc_exe).ok()?;
        let metadata = proc_exe.metadata().ok()?;
        Some(Self {
            process,
            proc_exe,
            executable,
            identity: (metadata.dev(), metadata.ino()),
        })
    }

    fn client(socket: &UnixStream) -> Option<Self> {
        socket.local_addr().ok()?.as_pathname()?;
        socket.peer_addr().ok()?;
        if sockopt::socket_type(socket).ok()? != SocketType::STREAM {
            return None;
        }
        let peer = sockopt::socket_peercred(socket).ok()?;
        Self::pin(peer.pid, peer.uid.as_raw(), None)
    }

    fn current(&self) -> bool {
        std::fs::read_link(&self.proc_exe).is_ok_and(|path| path == self.executable)
            && self
                .proc_exe
                .metadata()
                .is_ok_and(|m| (m.dev(), m.ino()) == self.identity)
            && quiet(&self.process, PollFlags::IN)
    }
}

struct Shell {
    owner: OwnedUniqueName,
    peer: Peer,
}

async fn owner(bus: &DBusProxy<'_>) -> Option<OwnedUniqueName> {
    bus.get_name_owner(NAME.try_into().ok()?).await.ok()
}

impl Shell {
    async fn resolve(bus: &DBusProxy<'_>, expected: &Path) -> Option<Self> {
        let owner = owner(bus).await?;
        let creds = bus.get_connection_credentials((&owner).into()).await.ok()?;
        let pid = Pid::from_raw(i32::try_from(creds.process_id()?).ok()?)?;
        let uid = creds.unix_user_id()?;
        let process = creds
            .process_fd()
            .map(|fd| fd.as_fd().try_clone_to_owned())
            .transpose()
            .ok()?;
        let peer = Peer::pin(pid, uid, process)?;
        if peer.executable != expected || expected.canonicalize().ok()? != expected {
            return None;
        }
        let installed = expected.metadata().ok()?;
        (peer.identity == (installed.dev(), installed.ino())).then_some(Self { owner, peer })
    }

    async fn inspect(&self, connection: &Connection, socket: &UnixStream) -> Option<bool> {
        // Never send a descriptor to a movable well-known name.
        let reply = connection
            .call_method(
                Some(&self.owner),
                PATH,
                Some(NAME),
                "RequestAudioInspection",
                &Fd::from(socket.as_fd()),
            )
            .await
            .ok()?;
        if reply.header().sender()?.as_str() != self.owner.as_str() {
            return None;
        }
        reply.body().deserialize().ok()
    }
}

async fn ask(
    address: Address,
    socket: &UnixStream,
    expected: &Path,
    deadline: Instant,
) -> Option<bool> {
    if !matches!(address.transport(), Transport::Unix(_)) {
        return None;
    }
    let client = Peer::client(socket)?;
    let connection = Builder::address(address).ok()?.build().await.ok()?;
    let bus = DBusProxy::new(&connection).await.ok()?;
    let mut changes = bus
        .receive_name_owner_changed_with_args(&[(0, NAME)])
        .await
        .ok()?;
    let shell = Shell::resolve(&bus, expected).await?;
    let valid = || {
        Instant::now() < deadline
            && client.current()
            && shell.peer.current()
            && quiet(socket, PollFlags::RDHUP)
    };
    let request = async {
        if owner(&bus).await? != shell.owner || !valid() {
            return None;
        }
        let approved = shell.inspect(&connection, socket).await?;
        Some(approved && owner(&bus).await? == shell.owner && valid())
    };
    tokio::select! {
        biased;
        _ = poll_fn(|cx| std::pin::Pin::new(&mut changes).poll_next(cx)) => None,
        () = async { while valid() { sleep(Duration::from_millis(50)).await; } } => None,
        result = request => result,
    }
}

async fn bounded(
    address: Address,
    socket: &UnixStream,
    expected: &Path,
    deadline: Instant,
) -> bool {
    let deadline = deadline.min(Instant::now() + PROMPT_LIMIT);
    matches!(
        timeout_at(deadline.into(), ask(address, socket, expected, deadline)).await,
        Ok(Some(true))
    ) && Instant::now() < deadline
}

pub async fn request_audio_inspection(client: &UnixStream, deadline: Instant) -> bool {
    let Ok(broker) = std::env::current_exe() else {
        return false;
    };
    let Ok(address) = Address::session() else {
        return false;
    };
    bounded(
        address,
        client,
        &broker.with_file_name("kylver-shell"),
        deadline,
    )
    .await
}

#[cfg(test)]
mod tests;
