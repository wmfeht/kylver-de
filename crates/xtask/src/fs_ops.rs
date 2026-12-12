//! Safe, atomic filesystem operations and managed-file protection helpers.
//!
//! All file and directory writes stage content in a sibling temporary path inside the destination
//! parent directory before renaming into place, ensuring same-filesystem atomicity and leaving no
//! stray staging or backup directories on either success or failure.

use std::fs::{self, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};

/// Marker line written to every Kylver-managed unit, D-Bus activation file, and user desktop entry.
pub const MANAGED_MARKER: &str = "# managed-by: kylver";

/// Default POSIX permission mode for installed executables.
pub const MODE_EXECUTABLE: u32 = 0o755;

/// Default POSIX permission mode for installed non-executable data, unit, desktop, and D-Bus files.
pub const MODE_DATA_FILE: u32 = 0o644;

/// Default POSIX permission mode for installed directories.
pub const MODE_DIR: u32 = 0o755;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Result of attempting to install a managed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedWriteOutcome {
    /// File was created or updated atomically.
    Written,
    /// Existing managed file already had identical bytes and permissions.
    Unchanged,
    /// Existing path was not managed by Kylver (or was a symlink/directory) and was left untouched.
    SkippedUnmanaged,
}

/// Result of attempting to remove a managed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedRemoveOutcome {
    /// Managed file existed and was removed.
    Removed,
    /// Path did not exist.
    Missing,
    /// Existing path was not managed by Kylver (or was a symlink/directory) and was left untouched.
    PreservedUnmanaged,
}

/// RAII guard that removes a staging file or directory unless explicitly disarmed.
struct TempPathGuard {
    path: PathBuf,
    is_dir: bool,
    armed: bool,
}

impl TempPathGuard {
    fn new(path: PathBuf, is_dir: bool) -> Self {
        Self {
            path,
            is_dir,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.is_dir {
            let _ = fs::remove_dir_all(&self.path);
        } else {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Returns `true` if `path` exists (including dangling symlinks).
#[must_use]
pub fn path_exists_or_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Returns `true` iff `path` is a regular file (not a symlink or directory) containing an exact
/// line equal to [`MANAGED_MARKER`].
pub fn is_managed_file(path: &Path) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(err).with_context(|| format!("inspect metadata of {}", path.display()));
        }
    };

    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(false);
    }

    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text
        .lines()
        .any(|line| line.trim_end_matches('\r') == MANAGED_MARKER))
}

fn next_temp_suffix() -> String {
    let pid = std::process::id();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{pid}.{seq}")
}

fn create_unique_temp_file(parent: &Path, stem: &str) -> Result<(PathBuf, fs::File)> {
    fs::create_dir_all(parent)
        .with_context(|| format!("create parent directory {}", parent.display()))?;
    for _ in 0..128 {
        let candidate = parent.join(format!(".{stem}.tmp.{}", next_temp_suffix()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("create staging file {}", candidate.display()));
            }
        }
    }
    bail!(
        "exhausted unique staging file attempts in {}",
        parent.display()
    );
}

fn create_unique_temp_dir(parent: &Path, stem: &str, tag: &str) -> Result<PathBuf> {
    fs::create_dir_all(parent)
        .with_context(|| format!("create parent directory {}", parent.display()))?;
    for _ in 0..128 {
        let candidate = parent.join(format!(".{stem}.{tag}.{}", next_temp_suffix()));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("create staging directory {}", candidate.display()));
            }
        }
    }
    bail!(
        "exhausted unique staging directory attempts in {}",
        parent.display()
    );
}

/// Atomically writes `bytes` to `target` with exact POSIX `mode` (e.g. `0o644` or `0o755`).
///
/// Returns `Ok(true)` if the file was written or replaced, or `Ok(false)` if an existing regular
/// file at `target` already had identical contents and permissions.
pub fn atomic_write_file(target: &Path, bytes: &[u8], mode: u32) -> Result<bool> {
    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.is_file()
        && !meta.file_type().is_symlink()
        && (meta.permissions().mode() & 0o777) == (mode & 0o777)
        && fs::read(target).ok().as_deref() == Some(bytes)
    {
        return Ok(false);
    }

    let parent = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("target path has no parent: {}", target.display()))?;
    let stem = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");

    let (tmp_path, mut file) = create_unique_temp_file(parent, stem)?;
    let mut guard = TempPathGuard::new(tmp_path.clone(), false);

    file.write_all(bytes)
        .with_context(|| format!("write staging file {}", tmp_path.display()))?;
    file.flush()
        .with_context(|| format!("flush staging file {}", tmp_path.display()))?;
    drop(file);

    fs::set_permissions(&tmp_path, Permissions::from_mode(mode))
        .with_context(|| format!("set mode {mode:#o} on {}", tmp_path.display()))?;

    fs::rename(&tmp_path, target).with_context(|| {
        format!(
            "atomically move {} -> {}",
            tmp_path.display(),
            target.display()
        )
    })?;
    guard.disarm();
    Ok(true)
}

/// Atomically installs a binary from `src` to `dst` with mode `0o755`.
///
/// Staging in `dst.parent()` and renaming avoids `ETXTBSY` when replacing a running executable.
pub fn atomic_install_binary(src: &Path, dst: &Path) -> Result<bool> {
    let bytes = fs::read(src).with_context(|| format!("read binary {}", src.display()))?;
    atomic_write_file(dst, &bytes, MODE_EXECUTABLE)
}

/// Installs a Kylver-managed file with mode `0o644`, refusing to overwrite an existing unmanaged
/// user file or symlink.
pub fn install_managed_file(target: &Path, content: &str) -> Result<ManagedWriteOutcome> {
    if path_exists_or_symlink(target) && !is_managed_file(target)? {
        return Ok(ManagedWriteOutcome::SkippedUnmanaged);
    }

    let changed = atomic_write_file(target, content.as_bytes(), MODE_DATA_FILE)?;
    if changed {
        Ok(ManagedWriteOutcome::Written)
    } else {
        Ok(ManagedWriteOutcome::Unchanged)
    }
}

/// Removes a Kylver-managed file only if it carries [`MANAGED_MARKER`].
pub fn remove_managed_file(target: &Path) -> Result<ManagedRemoveOutcome> {
    if !path_exists_or_symlink(target) {
        return Ok(ManagedRemoveOutcome::Missing);
    }

    if !is_managed_file(target)? {
        return Ok(ManagedRemoveOutcome::PreservedUnmanaged);
    }

    fs::remove_file(target).with_context(|| format!("remove managed file {}", target.display()))?;
    Ok(ManagedRemoveOutcome::Removed)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("create directory {}", dst.display()))?;
    fs::set_permissions(dst, Permissions::from_mode(MODE_DIR))
        .with_context(|| format!("set directory mode on {}", dst.display()))?;

    let mut entries: Vec<_> = fs::read_dir(src)
        .with_context(|| format!("read source directory {}", src.display()))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("iterate source directory {}", src.display()))?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path)
            .with_context(|| format!("stat {}", src_path.display()))?;
        let file_type = meta.file_type();

        if file_type.is_symlink() {
            let link_target = fs::read_link(&src_path)
                .with_context(|| format!("read symlink {}", src_path.display()))?;
            symlink(&link_target, &dst_path).with_context(|| {
                format!(
                    "create symlink {} -> {}",
                    dst_path.display(),
                    link_target.display()
                )
            })?;
        } else if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path).with_context(|| {
                format!("copy {} -> {}", src_path.display(), dst_path.display())
            })?;
            let target_mode = if (meta.permissions().mode() & 0o111) != 0 {
                MODE_EXECUTABLE
            } else {
                MODE_DATA_FILE
            };
            fs::set_permissions(&dst_path, Permissions::from_mode(target_mode))
                .with_context(|| format!("set mode on {}", dst_path.display()))?;
        }
    }
    Ok(())
}

/// Atomically replaces directory `dst` with a fresh copy of `src` using a sibling staging
/// directory and backup/rollback swap.
///
/// Stale files in `dst` are removed completely while ensuring `dst` is restored if the swap fails.
pub fn atomic_sync_dir(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() {
        bail!("source directory does not exist: {}", src.display());
    }

    let parent = dst
        .parent()
        .ok_or_else(|| anyhow::anyhow!("destination path has no parent: {}", dst.display()))?;
    let stem = dst.file_name().and_then(|s| s.to_str()).unwrap_or("dir");

    let staging = create_unique_temp_dir(parent, stem, "tmp")?;
    let mut staging_guard = TempPathGuard::new(staging.clone(), true);

    copy_dir_recursive(src, &staging)?;
    fs::set_permissions(&staging, Permissions::from_mode(MODE_DIR))
        .with_context(|| format!("set mode on staging dir {}", staging.display()))?;

    if path_exists_or_symlink(dst) {
        let backup_parent = create_unique_temp_dir(parent, stem, "bak")?;
        let backup_prev = backup_parent.join("prev");

        fs::rename(dst, &backup_prev).with_context(|| {
            format!(
                "move existing {} to backup {}",
                dst.display(),
                backup_prev.display()
            )
        })?;

        match fs::rename(&staging, dst) {
            Ok(()) => {
                staging_guard.disarm();
                fs::remove_dir_all(&backup_parent).with_context(|| {
                    format!("remove backup directory {}", backup_parent.display())
                })?;
            }
            Err(err) => {
                // Roll back the previous directory so the destination is never left missing.
                let _ = fs::rename(&backup_prev, dst);
                let _ = fs::remove_dir_all(&backup_parent);
                return Err(err).with_context(|| {
                    format!(
                        "swap staged directory {} into {}",
                        staging.display(),
                        dst.display()
                    )
                });
            }
        }
    } else {
        fs::rename(&staging, dst).with_context(|| {
            format!(
                "move staged directory {} into {}",
                staging.display(),
                dst.display()
            )
        })?;
        staging_guard.disarm();
    }

    Ok(())
}

/// Joins an absolute or relative POSIX prefix (such as `/usr`) beneath a staging `destdir`.
///
/// Unlike `Path::join`, this strips any leading `/` from `prefix` so `destdir` is never discarded.
#[must_use]
pub fn join_destdir(destdir: &Path, prefix: &Path) -> PathBuf {
    let stripped = prefix.strip_prefix("/").unwrap_or(prefix);
    if stripped.as_os_str().is_empty() {
        destdir.to_path_buf()
    } else {
        destdir.join(stripped)
    }
}
