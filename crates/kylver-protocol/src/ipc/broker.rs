// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::{env, fs};

use rustix::net::sockopt::socket_peercred;
use rustix::process::geteuid;

pub const READY: &[u8] = b"kylver-broker/v1/ready\n";

#[must_use]
pub fn readiness_path(control: &Path) -> PathBuf {
    let mut name = control.as_os_str().to_owned();
    name.push(".broker");
    name.into()
}

pub struct TrustedExecutable {
    canonical: PathBuf,
    device: u64,
    inode: u64,
}

impl TrustedExecutable {
    #[must_use]
    pub fn sibling(name: &str, explicit: Option<&Path>) -> Option<Self> {
        let path = match explicit {
            Some(path) => path.to_owned(),
            None => env::current_exe().ok()?.with_file_name(name),
        };
        let canonical = path.canonicalize().ok()?;
        let metadata = canonical.metadata().ok()?;
        metadata.is_file().then(|| Self {
            canonical,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    pub fn authenticates(&self, peer: &impl AsFd) -> bool {
        let Ok(credentials) = socket_peercred(peer) else {
            return false;
        };
        if credentials.uid != geteuid() || credentials.pid.as_raw_pid() <= 0 {
            return false;
        }
        let exe = PathBuf::from(format!("/proc/{}/exe", credentials.pid.as_raw_pid()));
        fs::read_link(&exe).is_ok_and(|path| path == self.canonical)
            && exe
                .metadata()
                .is_ok_and(|m| m.dev() == self.device && m.ino() == self.inode)
    }
}

pub mod live;
pub mod panel;
pub mod scene;
