// SPDX-License-Identifier: MIT

use super::{PickerError, THUMBNAIL_ROOT_DIR_NAME};
use crate::restore_tokens::{PrivateDirError, ensure_private_dir_strict};
use rustix::{
    fs::{Mode, OFlags, fchmod, open as rustix_open},
    io::Errno,
};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tracing::debug;

/// Maximum sanitized directory component length derived from a request ID.
const MAX_SANITIZED_REQUEST_ID_LEN: usize = 64;

/// Sanitizes an arbitrary request ID into a safe single path component containing only ASCII
/// alphanumerics, `-`, and `_` (bounded to `64` bytes).
#[must_use]
pub fn sanitize_request_id_for_path(request_id: &str) -> String {
    let mut sanitized = String::with_capacity(request_id.len().min(MAX_SANITIZED_REQUEST_ID_LEN));
    for ch in request_id.chars() {
        if sanitized.len() >= MAX_SANITIZED_REQUEST_ID_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    let trimmed = sanitized.trim_matches('_');
    if trimmed.is_empty() {
        "req".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Resolves the default root directory for ephemeral ScreenCast picker thumbnails:
/// `$XDG_RUNTIME_DIR/kylver-portal-thumbs`.
#[must_use]
pub fn default_thumbnail_root_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join(THUMBNAIL_ROOT_DIR_NAME))
}

/// RAII guard owning an ephemeral `0o700` per-request thumbnail directory.
///
/// Removes the entire request thumbnail directory when dropped so captured previews never linger
/// on disk after `PickSources` settles or cancels.
#[derive(Debug)]
pub struct ThumbnailDirGuard {
    dir: PathBuf,
}

impl ThumbnailDirGuard {
    /// Creates a `0o700` request directory under `root_dir` (refusing symlinks on both `root_dir`
    /// and the per-request directory).
    ///
    /// # Errors
    /// Returns [`PickerError::SymlinkRefused`] or [`PickerError::Io`] on permission/path failure.
    pub fn create_in(root_dir: &Path, request_id: &str) -> Result<Self, PickerError> {
        ensure_private_dir_no_symlink(root_dir)?;
        let safe_id = sanitize_request_id_for_path(request_id);
        let suffix = crate::restore_tokens::generate_restore_token()
            .unwrap_or_else(|_| format!("pid{}", std::process::id()));
        let short_suffix: String = suffix.chars().take(8).collect();
        let dir = root_dir.join(format!("{safe_id}-{short_suffix}"));

        if let Ok(meta) = fs::symlink_metadata(&dir)
            && meta.file_type().is_symlink()
        {
            return Err(PickerError::SymlinkRefused(dir));
        }

        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        builder.create(&dir)?;

        let dir_fd = rustix_open(
            &dir,
            OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|errno| {
            if errno == Errno::LOOP {
                PickerError::SymlinkRefused(dir.clone())
            } else {
                PickerError::Io(io::Error::from(errno))
            }
        })?;
        fchmod(&dir_fd, Mode::RWXU).map_err(|errno| PickerError::Io(io::Error::from(errno)))?;

        Ok(Self { dir })
    }

    /// Creates a `0o700` request directory under [`default_thumbnail_root_dir`].
    ///
    /// Returns `Ok(None)` when `$XDG_RUNTIME_DIR` is unset (allowing picker flow to proceed
    /// cleanly without thumbnails).
    ///
    /// # Errors
    /// Returns [`PickerError`] if the runtime directory exists as a symlink or cannot be created.
    pub fn create_default(request_id: &str) -> Result<Option<Self>, PickerError> {
        let Some(root) = default_thumbnail_root_dir() else {
            return Ok(None);
        };
        Self::create_in(&root, request_id).map(Some)
    }

    /// Returns the filesystem path of the ephemeral per-request thumbnail directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes `png_bytes` to `<dir>/thumb-<index>.png` using `create_new(true)` (`O_CREAT|O_EXCL`)
    /// and mode `0o600` (never following symlinks).
    ///
    /// # Errors
    /// Returns [`PickerError::Io`] if creating or writing the thumbnail file fails.
    pub fn write_thumbnail_png(
        &self,
        index: usize,
        png_bytes: &[u8],
    ) -> Result<PathBuf, PickerError> {
        write_thumbnail_png_in(&self.dir, index, png_bytes)
    }
}

pub(super) fn write_thumbnail_png_in(
    dir: &Path,
    index: usize,
    png_bytes: &[u8],
) -> Result<PathBuf, PickerError> {
    let path = dir.join(format!("thumb-{index}.png"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(png_bytes)?;
    Ok(path)
}

impl Drop for ThumbnailDirGuard {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.dir)
            && err.kind() != io::ErrorKind::NotFound
        {
            debug!(
                dir = %self.dir.display(),
                error = %err,
                "failed to clean up ephemeral ScreenCast thumbnail directory"
            );
        }
    }
}

fn ensure_private_dir_no_symlink(dir: &Path) -> Result<(), PickerError> {
    ensure_private_dir_strict(dir).map_err(|err| match err {
        PrivateDirError::Symlink(path) => PickerError::SymlinkRefused(path),
        PrivateDirError::Io(io_err) => PickerError::Io(io_err),
    })
}
