// SPDX-License-Identifier: MIT

use std::fs::{self, File, Metadata};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::broker::TrustedExecutable;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use rustix::net::sockopt::socket_peercred;
use rustix::process::{Pid, PidfdFlags, geteuid, pidfd_open};

const BWRAP: &str = "/usr/bin/bwrap";
const SOCKET: &str = "/run/kylver/broker.sock";
const NAMESPACES: [&str; 6] = ["mnt", "pid", "user", "net", "ipc", "uts"];

fn same_file(a: &Metadata, b: &Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

struct Process {
    pid: Pid,
    fd: OwnedFd,
    path: PathBuf,
}

impl Process {
    fn pin(pid: Pid) -> Option<Self> {
        if pid.as_raw_pid() <= 0 {
            return None;
        }
        Some(Self {
            pid,
            fd: pidfd_open(pid, PidfdFlags::NONBLOCK).ok()?,
            path: format!("/proc/{}", pid.as_raw_pid()).into(),
        })
    }

    fn peer(stream: &UnixStream) -> Option<Self> {
        let cred = socket_peercred(stream).ok()?;
        let process = Self::pin(cred.pid)?;
        (cred.uid == geteuid() && socket_peercred(stream).ok()?.pid == process.pid)
            .then_some(process)
    }

    fn alive(&self) -> bool {
        matches!(
            poll(
                &mut [PollFd::new(&self.fd, PollFlags::IN)],
                Some(&Timespec::default())
            ),
            Ok(0)
        )
    }

    fn read(&self, name: &str) -> Option<String> {
        const LIMIT: u64 = 65536;
        let mut text = String::new();
        let len = File::open(self.path.join(name))
            .ok()?
            .take(LIMIT + 1)
            .read_to_string(&mut text)
            .ok()?;
        (len as u64 <= LIMIT).then_some(text)
    }

    fn is_bwrap(&self) -> bool {
        let exe = self.path.join("exe");
        fs::read_link(&exe).is_ok_and(|name| name == Path::new(BWRAP))
            && exe.metadata().is_ok_and(|m| {
                Path::new(BWRAP)
                    .metadata()
                    .is_ok_and(|installed| same_file(&m, &installed))
            })
    }

    fn bwrap_parent(&self) -> Option<Self> {
        let parent = Self::pin(parent_pid(&self.read("status")?)?)?;
        parent.is_bwrap().then_some(parent)
    }

    fn namespace(&self, name: &str) -> Option<Metadata> {
        self.path.join("ns").join(name).metadata().ok()
    }

    fn mounted(&self, name: &str) -> Option<Metadata> {
        let root = File::open(self.path.join("root")).ok()?;
        let fd = openat2(
            root,
            name,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::IN_ROOT | ResolveFlags::NO_SYMLINKS,
        )
        .ok()?;
        File::from(fd).metadata().ok()
    }
}

fn field<'a>(status: &'a str, key: &str) -> Option<&'a str> {
    status
        .lines()
        .find_map(|s| s.strip_prefix(key))
        .map(str::trim)
}

fn parent_pid(status: &str) -> Option<Pid> {
    Pid::from_raw(field(status, "PPid:")?.parse().ok()?)
}

fn restricted(status: &str) -> bool {
    field(status, "NoNewPrivs:") == Some("1")
        && ["CapEff:", "CapPrm:", "CapAmb:"].iter().all(|name| {
            field(status, name).and_then(|x| u64::from_str_radix(x, 16).ok()) == Some(0)
        })
}

fn private_mounts(info: &str) -> Option<()> {
    let mut required = vec!["/", "/usr", SOCKET, "/dev", "/tmp", "/proc"];
    let mut seen = std::collections::BTreeSet::new();
    for line in info.lines() {
        let (left, right) = line.split_once(" - ")?;
        let mut fields = left.split_ascii_whitespace();
        let mount = fields.nth(4)?;
        let options = fields.next()?;
        let kind = right.split_ascii_whitespace().next()?;
        let permitted = match mount {
            "/" | "/dev" | "/tmp" => kind == "tmpfs",
            "/usr" | SOCKET => options.split(',').any(|o| o == "ro"),
            "/proc" => kind == "proc",
            "/dev/pts" | "/dev/console" => kind == "devpts",
            "/dev/null" | "/dev/zero" | "/dev/full" | "/dev/random" | "/dev/urandom"
            | "/dev/tty" => matches!(kind, "devtmpfs" | "tmpfs"),
            _ => false,
        };
        if !permitted || !seen.insert(mount) {
            return None;
        }
        required.retain(|&path| path != mount);
    }
    required.is_empty().then_some(())
}

pub(super) struct Launcher {
    owner: Process,
    socket: Metadata,
}

impl Launcher {
    pub(super) fn verify(stream: &UnixStream, socket: &Path) -> Option<Self> {
        let owner = Process::peer(stream)?;
        let trusted = TrustedExecutable::sibling("kylverctl", None)?;
        if !trusted.authenticates(stream) || !owner.alive() {
            return None;
        }
        Some(Self {
            owner,
            socket: socket.symlink_metadata().ok()?,
        })
    }

    fn verified_imports(&self, child: &Process) -> Option<()> {
        if !restricted(&child.read("status")?) {
            return None;
        }
        if !same_file(&self.socket, &child.mounted(SOCKET)?) {
            return None;
        }
        let usr = Path::new("/usr").metadata().ok()?;
        same_file(&usr, &child.mounted("/usr")?).then_some(())
    }

    pub(super) fn identify(self, client: &UnixStream) -> Option<Proof> {
        let child = Process::peer(client)?;
        // The fixed launcher starts a bwrap monitor and a PID-namespace reaper.
        let init = child.bwrap_parent()?;
        let monitor = init.bwrap_parent()?;
        if parent_pid(&monitor.read("status")?)? != self.owner.pid {
            return None;
        }
        self.verified_imports(&child)?;
        private_mounts(&child.read("mountinfo")?)?;
        let proof = Proof {
            owner: self.owner,
            monitor,
            init,
            child,
        };
        proof.current().then_some(proof)
    }
}

pub(crate) struct Proof {
    owner: Process,
    monitor: Process,
    init: Process,
    child: Process,
}

impl Proof {
    pub(crate) fn current(&self) -> bool {
        NAMESPACES
            .iter()
            .all(|name| self.isolated(name) == Some(true))
            && [&self.owner, &self.monitor, &self.init, &self.child]
                .iter()
                .all(|p| p.alive())
    }

    fn isolated(&self, name: &str) -> Option<bool> {
        let peer = self.child.namespace(name)?;
        let init = self.init.namespace(name)?;
        let host = Path::new("/proc/self/ns").join(name).metadata().ok()?;
        Some(same_file(&peer, &init) && !same_file(&peer, &host))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_mounts_must_be_complete_private_and_read_only_for_imports() {
        let valid = "1 0 0:1 / / rw - tmpfs tmpfs rw
2 1 0:2 /usr /usr ro,nosuid - ext4 /dev/root rw
3 1 0:3 / /dev rw - tmpfs tmpfs rw
4 1 0:4 / /proc rw - proc proc rw
5 1 0:5 / /tmp rw - tmpfs tmpfs rw
6 1 0:6 /socket /run/kylver/broker.sock ro - tmpfs tmpfs rw";
        assert!(private_mounts(valid).is_some());
        for bad in [
            valid.replace("ro,nosuid", "rw,nosuid"),
            valid.replace("sock ro ", "sock rw "),
            valid.replace(" - proc ", " - ext4 "),
            valid.replace("/tmp rw", "/home rw"),
            format!("{valid}\n7 1 0:7 / /other ro - tmpfs tmpfs rw"),
            format!("{valid}\n{valid}"),
            valid.lines().skip(1).collect::<Vec<_>>().join("\n"),
        ] {
            assert!(private_mounts(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn sandbox_allows_devpts_console_and_rejects_other_console_types() {
        let base = "1 0 0:1 / / rw - tmpfs tmpfs rw
2 1 0:2 /usr /usr ro,nosuid - ext4 /dev/root rw
3 1 0:3 / /dev rw - tmpfs tmpfs rw
4 1 0:4 / /proc rw - proc proc rw
5 1 0:5 / /tmp rw - tmpfs tmpfs rw
6 1 0:6 /socket /run/kylver/broker.sock ro - tmpfs tmpfs rw";
        let devpts = format!("{base}\n7 3 0:7 /0 /dev/console rw,nosuid - devpts devpts rw");
        assert!(private_mounts(&devpts).is_some());
        for kind in ["tmpfs", "devtmpfs", "ext4"] {
            let bad = format!("{base}\n7 3 0:7 /0 /dev/console rw,nosuid - {kind} {kind} rw");
            assert!(private_mounts(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn sandbox_requires_restricted_peer_status() {
        let status = "NoNewPrivs: 1\nCapEff: 0\nCapPrm: 0\nCapAmb: 0";
        assert!(restricted(status));
        assert!(!restricted(&status.replace("1", "0")));
        assert!(!restricted(&status.replace("Eff: 0", "Eff: 01")));
        assert!(!restricted("NoNewPrivs: 1"));
    }
}
