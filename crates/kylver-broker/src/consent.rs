// SPDX-License-Identifier: MIT

#[cfg(debug_assertions)]
mod client;
#[cfg(debug_assertions)]
mod demo;
pub mod live;
#[cfg(debug_assertions)]
pub mod panel;
#[cfg(debug_assertions)]
pub mod window;

#[cfg(debug_assertions)]
pub use demo::deliver_audio_demo;

#[cfg(debug_assertions)]
use crate::grants::Caller;
#[cfg(debug_assertions)]
use kylver_protocol::automation::Isolation;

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

#[cfg(debug_assertions)]
fn write_once(socket: &UnixStream, frame: &[u8]) -> std::io::Result<()> {
    use rustix::net::{SendFlags, send};
    let sent = send(socket, frame, SendFlags::DONTWAIT | SendFlags::NOSIGNAL)?;
    if sent != frame.len() {
        return Err(std::io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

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

    #[cfg(debug_assertions)]
    fn caller(&self, socket: &UnixStream, session: String) -> Option<Caller> {
        let peer = sockopt::socket_peercred(socket).ok()?;
        Some(Caller {
            uid: peer.uid.as_raw(),
            pid: peer.pid.as_raw_nonzero().unsigned_abs(),
            process_generation: rustix::fs::fstat(&self.process).ok()?.st_ino,
            session,
            isolation: Isolation::LocalUnconfined,
        })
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

    async fn call<T: serde::Serialize + zbus::zvariant::DynamicType>(
        &self,
        connection: &Connection,
        method: &str,
        args: &T,
    ) -> Option<zbus::Message> {
        // Never send a descriptor to a movable well-known name.
        let reply = connection
            .call_method(Some(&self.owner), PATH, Some(NAME), method, args)
            .await
            .ok()?;
        (reply.header().sender()?.as_str() == self.owner.as_str()).then_some(reply)
    }
}

struct Channel<'a> {
    socket: &'a UnixStream,
    client: Peer,
    shell: Shell,
    bus: DBusProxy<'a>,
    deadline: Instant,
}

impl Channel<'_> {
    fn current(&self) -> bool {
        Instant::now() < self.deadline
            && self.client.current()
            && self.shell.peer.current()
            && quiet(self.socket, PollFlags::RDHUP)
    }

    async fn trusted(&self) -> bool {
        owner(&self.bus).await.as_ref() == Some(&self.shell.owner) && self.current()
    }

    async fn prompt(&self, method: &str) -> Option<zbus::Message> {
        if !self.trusted().await {
            return None;
        }
        let reply = self
            .shell
            .call(
                self.bus.inner().connection(),
                method,
                &Fd::from(self.socket.as_fd()),
            )
            .await?;
        self.trusted().await.then_some(reply)
    }
}

struct AuthTarget<'a> {
    address: Address,
    socket: &'a UnixStream,
    expected: &'a Path,
    deadline: Instant,
}

async fn authenticated<T>(
    target: AuthTarget<'_>,
    request: impl AsyncFnOnce(&Channel<'_>) -> Option<T>,
) -> Option<T> {
    if !matches!(target.address.transport(), Transport::Unix(_)) {
        return None;
    }
    let client = Peer::client(target.socket)?;
    let connection = Builder::address(target.address).ok()?.build().await.ok()?;
    let bus = DBusProxy::new(&connection).await.ok()?;
    let mut changes = bus
        .receive_name_owner_changed_with_args(&[(0, NAME)])
        .await
        .ok()?;
    let shell = Shell::resolve(&bus, target.expected).await?;
    let channel = Channel {
        socket: target.socket,
        client,
        shell,
        bus,
        deadline: target.deadline,
    };
    tokio::select! {
        biased;
        _ = poll_fn(|cx| std::pin::Pin::new(&mut changes).poll_next(cx)) => None,
        () = async { while channel.current() { sleep(Duration::from_millis(50)).await; } } => None,
        result = request(&channel) => result,
    }
}

async fn bounded(
    address: Address,
    socket: &UnixStream,
    expected: &Path,
    deadline: Instant,
) -> bool {
    let deadline = deadline.min(Instant::now() + PROMPT_LIMIT);
    let target = AuthTarget {
        address,
        socket,
        expected,
        deadline,
    };
    let request = authenticated(target, async |channel| {
        channel
            .prompt("RequestAudioInspection")
            .await?
            .body()
            .deserialize::<bool>()
            .ok()
    });
    matches!(timeout_at(deadline.into(), request).await, Ok(Some(true)))
        && Instant::now() < deadline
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
