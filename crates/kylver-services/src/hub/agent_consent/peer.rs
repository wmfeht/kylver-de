// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{SocketType, sockopt};
use rustix::process::{Pid, PidfdFlags, getuid, pidfd_open};
use zbus::{Connection, fdo::DBusProxy, message::Header, names::BusName};

#[derive(Debug)]
pub(super) struct Peer {
    process: OwnedFd,
    pid: Pid,
    executable: PathBuf,
}

fn executable(pid: Pid) -> Option<PathBuf> {
    let path = PathBuf::from(format!("/proc/{}/exe", pid.as_raw_nonzero()));
    let resolved = path.canonicalize().ok()?;
    resolved.is_file().then_some(resolved)
}

fn trusted_broker(shell: &Path, actual: &Path) -> bool {
    let expected = shell.with_file_name("kylver-broker");
    expected == actual && expected.canonicalize().is_ok_and(|path| path == actual)
}

impl Peer {
    fn resolve(pid: Pid, uid: u32) -> Option<Self> {
        if uid != getuid().as_raw() || pid.as_raw_nonzero().get() <= 0 {
            return None;
        }
        let process = pidfd_open(pid, PidfdFlags::NONBLOCK).ok()?;
        Some(Self {
            process,
            pid,
            executable: executable(pid)?,
        })
    }

    pub(super) async fn broker(conn: &Connection, header: &Header<'_>) -> Option<Self> {
        let sender = BusName::from(header.sender()?.clone());
        let bus = DBusProxy::new(conn).await.ok()?;
        let uid = bus.get_connection_unix_user(sender.clone()).await.ok()?;
        let pid = bus.get_connection_unix_process_id(sender).await.ok()?;
        let peer = Self::resolve(Pid::from_raw(i32::try_from(pid).ok()?)?, uid)?;
        let shell = std::env::current_exe().ok()?.canonicalize().ok()?;
        trusted_broker(&shell, &peer.executable).then_some(peer)
    }

    pub(super) fn client(socket: &UnixStream) -> Option<Self> {
        if sockopt::socket_type(socket).ok()? != SocketType::STREAM || socket.peer_addr().is_err() {
            return None;
        }
        let credentials = sockopt::socket_peercred(socket).ok()?;
        Self::resolve(credentials.pid, credentials.uid.as_raw())
    }

    pub(super) fn raw_pid(&self) -> i32 {
        self.pid.as_raw_nonzero().get()
    }

    pub(super) fn label(&self) -> Option<String> {
        let name = self.executable.to_str()?;
        if name.len() > 64 || !name.bytes().all(is_safe_label_byte) {
            return None;
        }
        Some(format!("{} (PID {})", name, self.pid.as_raw_nonzero()))
    }

    pub(super) fn current(&self) -> bool {
        matches!(
            poll(
                &mut [PollFd::new(&self.process, PollFlags::IN)],
                Some(&Timespec::default())
            ),
            Ok(0)
        ) && executable(self.pid).as_deref() == Some(&self.executable)
    }
}

fn is_safe_label_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"/._+-".contains(&byte)
}

pub(super) fn connected(socket: &UnixStream) -> bool {
    matches!(
        poll(
            &mut [PollFd::new(socket, PollFlags::RDHUP)],
            Some(&Timespec::default())
        ),
        Ok(0)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_consent_rejects_wrong_uid_spoofed_executable_and_non_stream_peers() {
        let dir = tempfile::tempdir().expect("fixture");
        let shell = dir.path().join("kylver-shell");
        let expected = dir.path().join("kylver-broker");
        let other = dir.path().join("other");
        std::fs::write(&other, b"").expect("fixture");
        assert!(!trusted_broker(&shell, &other));
        std::os::unix::fs::symlink(&other, &expected).expect("symlink");
        assert!(!trusted_broker(&shell, &expected));
        assert!(Peer::resolve(rustix::process::getpid(), getuid().as_raw() ^ 1).is_none());
        let (datagram, _peer) = std::os::unix::net::UnixDatagram::pair().expect("datagram");
        assert!(Peer::client(&UnixStream::from(OwnedFd::from(datagram))).is_none());
    }
}
