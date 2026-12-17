// SPDX-License-Identifier: MIT

//! Filesystem checks and publication of the control socket.

use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, process};

use super::private_fallback_runtime_dir_with_uid;

const MAX_UNIX_SOCKET_PATH_BYTES: usize = 104;
static BIND_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) fn bind(path: &Path) -> io::Result<UnixListener> {
    let expected_uid = rustix::process::geteuid().as_raw();
    let shared_parent = match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) if !prepare_parent(parent, expected_uid)? => Some(parent),
        _ => None,
    };
    remove_stale_socket(path)?;
    if let Some(parent) = shared_parent {
        return bind_in_shared_dir(parent, path);
    }
    bind_directly(path)
}

/// Returns whether the socket can be bound privately in this directory.
fn prepare_parent(parent: &Path, expected_uid: u32) -> io::Result<bool> {
    let is_fallback = parent == private_fallback_runtime_dir_with_uid(expected_uid);
    let existed = fs::symlink_metadata(parent).is_ok();
    if !existed {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let meta = fs::symlink_metadata(parent)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "IPC socket parent directory must be a real directory, not a symlink",
        ));
    }
    if is_fallback || !existed {
        make_parent_private(parent, meta.uid(), expected_uid)?;
        return Ok(true);
    }
    Ok(meta.uid() == expected_uid && (meta.mode() & 0o077) == 0)
}

fn make_parent_private(parent: &Path, owner: u32, expected_uid: u32) -> io::Result<()> {
    if owner != expected_uid {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("IPC socket parent directory is owned by UID {owner}, expected {expected_uid}"),
        ));
    }
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
}

fn remove_stale_socket(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "refusing to remove non-socket path (symlink or regular file)",
        ));
    }
    if UnixStream::connect(path).is_ok() {
        return Err(io::Error::new(
            ErrorKind::AddrInUse,
            "another kylver instance is already listening on this socket",
        ));
    }
    fs::remove_file(path)
}

fn bind_directly(path: &Path) -> io::Result<UnixListener> {
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).inspect_err(|_| {
        let _ = fs::remove_file(path);
    })?;
    Ok(listener)
}

fn bind_in_shared_dir(parent: &Path, path: &Path) -> io::Result<UnixListener> {
    let seq = BIND_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = process::id();
    let stage_dir = parent.join(format!(".k-{pid}-{seq}"));
    let stage_sock = stage_dir.join("s");
    if stage_sock.as_os_str().len() > MAX_UNIX_SOCKET_PATH_BYTES {
        return bind_directly(path);
    }

    // Publish the socket only after setting its permissions in a private directory.
    fs::DirBuilder::new().mode(0o700).create(&stage_dir)?;
    let listener = UnixListener::bind(&stage_sock).inspect_err(|_| {
        let _ = fs::remove_dir(&stage_dir);
    })?;
    let publish = fs::set_permissions(&stage_sock, fs::Permissions::from_mode(0o600))
        .and_then(|()| fs::rename(&stage_sock, path));
    if publish.is_err() {
        let _ = fs::remove_file(&stage_sock);
    }
    let _ = fs::remove_dir(&stage_dir);
    publish?;
    Ok(listener)
}
