// SPDX-License-Identifier: MIT

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, IsTerminal};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use rustix::fs::{CWD, Mode, OFlags, openat};

use super::Connection;

const DESTINATION: &str = "/run/kylver/broker.sock";

fn pin_socket(runtime: &Path, id: &str) -> io::Result<File> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory = flags | OFlags::DIRECTORY;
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

fn check_stdio(stream: impl AsFd + IsTerminal) -> io::Result<()> {
    use rustix::fs::{FileType, fstat};

    let stat = fstat(&stream)?;
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Fifo | FileType::RegularFile => Ok(()),
        FileType::CharacterDevice
            if stream.is_terminal() || stat.st_rdev == std::fs::metadata("/dev/null")?.rdev() =>
        {
            Ok(())
        }
        _ => Err(io::ErrorKind::PermissionDenied.into()),
    }
}

pub(super) fn launch(
    connection: &mut Connection,
    path: &Path,
    command: &[OsString],
) -> io::Result<bool> {
    check_stdio(io::stdin())?;
    check_stdio(io::stdout())?;
    check_stdio(io::stderr())?;
    let runtime = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let id = connection.reserve_endpoint()?;
    let socket = pin_socket(runtime, &id)?;
    let mut launcher = Command::new("/usr/bin/bwrap");
    launcher
        .env_clear()
        .current_dir("/")
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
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
    pass_only_socket(&mut launcher, socket);
    Ok(launcher.status()?.success())
}

#[expect(unsafe_code, reason = "Linux close_range has no safe rustix binding")]
fn mark_descriptors() -> io::Result<()> {
    // SAFETY: This direct syscall takes only integers and marks descriptors without closing them.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[expect(unsafe_code, reason = "pre_exec must be async-signal-safe")]
fn pass_only_socket(launcher: &mut Command, socket: File) {
    // SAFETY: Only close_range and fcntl run after fork, with no allocation, locking or shared state.
    unsafe {
        launcher.pre_exec(move || {
            mark_descriptors()?;
            rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::empty())?;
            Ok(())
        });
    }
}
