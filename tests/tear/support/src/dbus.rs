// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

pub struct DbusDaemonGuard {
    child: Child,
    pub address: String,
}

impl DbusDaemonGuard {
    pub fn spawn() -> Result<Self, String> {
        let mut child = Command::new("/usr/bin/dbus-daemon")
            .args([
                "--session",
                "--address=unix:tmpdir=/tmp",
                "--print-address=1",
                "--nofork",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn dbus-daemon failed: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "dbus-daemon missing stdout".to_owned())?;
        let mut address = String::new();
        BufReader::new(stdout)
            .read_line(&mut address)
            .map_err(|e| format!("read dbus-daemon address failed: {e}"))?;
        let address = address.trim().to_owned();
        if address.is_empty() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("dbus-daemon returned empty address".to_owned());
        }
        Ok(Self { child, address })
    }
}

impl Drop for DbusDaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
