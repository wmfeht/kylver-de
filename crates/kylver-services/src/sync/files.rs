// SPDX-License-Identifier: MIT

use crate::ServiceError;
use std::fs::{self, OpenOptions};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    DEFAULT_SYNC_FILE_MODE, MAX_SYNC_TARGET_READ_BYTES, read_regular_file_bounded_optional,
};

use std::io::Write;

pub(super) fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, ServiceError> {
    read_regular_file_bounded_optional(path, MAX_SYNC_TARGET_READ_BYTES)
}

pub(super) fn read_optional_utf8(path: &Path) -> Result<Option<String>, ServiceError> {
    let Some(bytes) = read_optional_bytes(path)? else {
        return Ok(None);
    };
    String::from_utf8(bytes).map(Some).map_err(|err| {
        ServiceError::InvalidArgs(format!(
            "file `{}` is not valid UTF-8: {err}",
            path.display()
        ))
    })
}

#[cfg(unix)]
pub(super) fn existing_file_mode(path: &Path) -> Option<u32> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some(meta.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
pub(super) fn existing_file_mode(_path: &Path) -> Option<u32> {
    None
}

pub(super) fn validate_sync_file_mode(mode: Option<u32>) -> Result<u32, ServiceError> {
    let bits = mode.unwrap_or(DEFAULT_SYNC_FILE_MODE);
    if (bits & !0o644) != 0 || (bits & 0o600) != 0o600 {
        return Err(ServiceError::PermissionDenied(format!(
            "sync file mode `0o{bits:o}` is forbidden (must have owner rw and no execute or group/world write bits)"
        )));
    }
    Ok(bits)
}

pub(super) fn write_file_atomic_with_mode(
    path: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), ServiceError> {
    static NEXT_SYNC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sync-file");
    let pid = std::process::id();
    let seq = NEXT_SYNC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.kylver-sync.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            opts.mode(mode);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ServiceError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ServiceError::Io(err));
    }

    Ok(())
}

pub(super) fn replace_symlink_atomic(link_path: &Path, dest: &Path) -> Result<(), ServiceError> {
    static NEXT_LINK_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = link_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    #[cfg(unix)]
    {
        let file_name = link_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sync-link");
        let pid = std::process::id();
        let seq = NEXT_LINK_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_link =
            link_path.with_file_name(format!(".{file_name}.{pid}.{seq}.kylver-link.tmp"));
        std::os::unix::fs::symlink(dest, &tmp_link)?;
        if let Err(err) = fs::rename(&tmp_link, link_path) {
            let _ = fs::remove_file(&tmp_link);
            return Err(ServiceError::Io(err));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = (link_path, dest, &NEXT_LINK_SEQ);
        Err(ServiceError::Config(
            "symlink sync operations are only supported on Unix platforms".to_owned(),
        ))
    }
}

pub(super) fn metadata(path: &Path) -> Result<Option<fs::Metadata>, ServiceError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(ServiceError::Io(err)),
    }
}
