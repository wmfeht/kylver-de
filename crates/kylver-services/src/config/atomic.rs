// SPDX-License-Identifier: MIT

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ServiceError;

/// Writes `bytes` atomically to `path` via a unique sibling temporary file + `sync_all` + rename.
///
/// # Errors
/// Returns [`ServiceError::Io`] if directory creation, file writing, syncing, or renaming fails.
pub(crate) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), ServiceError> {
    write_file_atomic_inner(path, bytes, false)
}

/// Writes `bytes` atomically to `path` with strict owner-only permissions (`0600` file, `0700`
/// parent directory on Unix) so sensitive state such as clipboard history or notification records
/// is never world-readable.
///
/// # Errors
/// Returns [`ServiceError::Io`] if directory creation, file writing, syncing, or renaming fails.
pub(crate) fn write_file_atomic_private(path: &Path, bytes: &[u8]) -> Result<(), ServiceError> {
    write_file_atomic_inner(path, bytes, true)
}

#[cfg(unix)]
fn restrict_permissions(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let needs_chmod = fs::metadata(path)
        .map(|m| (m.permissions().mode() & 0o777) != mode)
        .unwrap_or(true);
    if needs_chmod {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }
}

fn write_temp(path: &Path, bytes: &[u8], private: bool) -> std::io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn write_file_atomic_inner(path: &Path, bytes: &[u8], private: bool) -> Result<(), ServiceError> {
    static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        if private {
            restrict_permissions(parent, 0o700);
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let pid = std::process::id();
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));

    let result = write_temp(&tmp_path, bytes, private).and_then(|()| fs::rename(&tmp_path, path));
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp_path);
        return Err(ServiceError::Io(err));
    }
    #[cfg(unix)]
    if private {
        restrict_permissions(path, 0o600);
    }
    Ok(())
}
