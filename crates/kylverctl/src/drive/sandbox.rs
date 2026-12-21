// SPDX-License-Identifier: MIT

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::process::Command;

use rustix::fs::{CWD, Mode, OFlags, openat};

use super::Connection;

const DESTINATION: &str = "/run/kylver/broker.sock";

fn pin_socket(runtime: &Path, id: &str) -> io::Result<File> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW;
    let directory = flags | OFlags::CLOEXEC | OFlags::DIRECTORY;
    let mut root = openat(CWD, runtime, directory, Mode::empty())?;
    let uid = rustix::process::geteuid().as_raw();
    for component in ["kylver-agent", id] {
        let next = File::from(openat(root, component, directory, Mode::empty())?);
        let metadata = next.metadata()?;
        if metadata.mode() & 0o777 != 0o700 || metadata.uid() != uid {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        root = next.into();
    }
    // Bubblewrap consumes the inherited path descriptor, pinning the validated inode until mount.
    let file = File::from(openat(root, "broker.sock", flags, Mode::empty())?);
    let meta = file.metadata()?;
    if !meta.file_type().is_socket()
        || meta.mode() & 0o777 != 0o600
        || meta.uid() != uid
        || meta.nlink() != 1
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

pub(super) fn launch(
    connection: &mut Connection,
    path: &Path,
    command: &[OsString],
) -> io::Result<bool> {
    let runtime = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let id = connection.reserve_endpoint()?;
    let socket = pin_socket(runtime, &id)?;
    let mut launcher = Command::new("/usr/bin/bwrap");
    launcher
        .env_clear()
        .current_dir("/")
        .args([
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
        ])
        .args(["--ro-bind", "/usr", "/usr"])
        .args([
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
        ])
        .args(["--symlink", "usr/bin", "/bin"])
        .args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"])
        .args(["--chdir", "/tmp", "--setenv", "PATH", "/usr/bin"])
        .args(["--setenv", "KYLVER_BROKER_SOCKET", DESTINATION])
        .args(["--perms", "0700", "--dir", "/run/kylver"])
        .arg("--ro-bind-fd")
        .arg(socket.as_raw_fd().to_string())
        .arg(DESTINATION)
        .arg("--")
        .args(command);
    Ok(launcher.status()?.success())
}
