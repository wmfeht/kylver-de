// SPDX-License-Identifier: MIT

use std::fs;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::{fs::MetadataExt, net::UnixListener};
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::{
    bind_listener,
    broker::{READY, TrustedExecutable, readiness_path},
};

use crate::state::KylverState;

pub(super) struct BrokerProbe {
    listener: UnixListener,
    executable: TrustedExecutable,
    path: PathBuf,
    identity: (u64, u64),
}

impl BrokerProbe {
    pub(super) fn bind(control: &Path, binary: Option<&Path>) -> Option<Self> {
        let executable = TrustedExecutable::sibling("kylver-broker", binary)?;
        let path = readiness_path(control);
        let listener = bind_listener(&path).ok()?;
        let metadata = path.symlink_metadata().ok()?;
        let probe = Self {
            listener,
            executable,
            path,
            identity: (metadata.dev(), metadata.ino()),
        };
        probe.listener.set_nonblocking(true).ok()?;
        Some(probe)
    }

    pub(super) fn poll_fd(&self) -> std::io::Result<OwnedFd> {
        self.listener.as_fd().try_clone_to_owned()
    }

    pub(super) fn poll(&self, state: &KylverState) {
        // Connecting is the only operation. Never decode requests or hold an idle peer.
        for _ in 0..4 {
            let Ok((mut peer, _)) = self.listener.accept() else {
                break;
            };
            if peer.set_nonblocking(true).is_ok()
                && self.executable.authenticates(&peer)
                && state.shell.supports_protection()
                && !state.capture_blocked()
            {
                let _ = peer.write_all(READY);
            }
        }
    }
}

impl Drop for BrokerProbe {
    fn drop(&mut self) {
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|m| (m.dev(), m.ino()) == self.identity)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
