// SPDX-License-Identifier: MIT

use std::fs::{self, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use rustix::fs::{Mode, OFlags, open};

pub const MANAGED_MARKER: &str = "# managed-by: kylver";

pub const MODE_EXECUTABLE: u32 = 0o755;

pub const MODE_DATA_FILE: u32 = 0o644;

pub const MODE_DIR: u32 = 0o755;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedWriteOutcome {
    Written,
    Unchanged,
    SkippedUnmanaged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedRemoveOutcome {
    Removed,
    Missing,
    PreservedUnmanaged,
}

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

#[must_use]
pub fn path_exists_or_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn open_regular_nofollow(path: &Path) -> std::io::Result<Option<(fs::File, fs::Metadata)>> {
    let fd = match open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP) => return Ok(None),
        Err(err) => return Err(std::io::Error::from(err)),
    };
    let file = fs::File::from(fd);
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    Ok(Some((file, meta)))
}

pub fn is_managed_file(path: &Path) -> Result<bool> {
    let Some((mut file, _)) = open_regular_nofollow(path)
        .with_context(|| format!("inspect and open {}", path.display()))?
    else {
        return Ok(false);
    };

    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("read {}", path.display()))?;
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
    create_staging(parent, &format!(".{stem}.tmp"), "file", |path| {
        OpenOptions::new().write(true).create_new(true).open(path)
    })
}

fn create_unique_temp_dir(parent: &Path, stem: &str, tag: &str) -> Result<PathBuf> {
    let prefix = format!(".{stem}.{tag}");
    let (path, ()) = create_staging(parent, &prefix, "directory", |path| fs::create_dir(path))?;
    Ok(path)
}

fn create_staging<T>(
    parent: &Path,
    prefix: &str,
    kind: &str,
    create: impl Fn(&Path) -> std::io::Result<T>,
) -> Result<(PathBuf, T)> {
    fs::create_dir_all(parent)
        .with_context(|| format!("create parent directory {}", parent.display()))?;
    for _ in 0..128 {
        let candidate = parent.join(format!("{prefix}.{}", next_temp_suffix()));
        match create(&candidate) {
            Ok(value) => return Ok((candidate, value)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("create staging {kind} {}", candidate.display()));
            }
        }
    }
    bail!(
        "exhausted unique staging {kind} attempts in {}",
        parent.display()
    );
}

fn regular_file_matches(target: &Path, bytes: &[u8], mode: u32) -> bool {
    let Ok(Some((mut file, meta))) = open_regular_nofollow(target) else {
        return false;
    };
    if (meta.permissions().mode() & 0o777) != (mode & 0o777) {
        return false;
    }
    let mut existing = Vec::new();
    file.read_to_end(&mut existing).is_ok() && existing == bytes
}

pub fn atomic_write_file(target: &Path, bytes: &[u8], mode: u32) -> Result<bool> {
    if regular_file_matches(target, bytes, mode) {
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

pub fn atomic_install_binary(src: &Path, dst: &Path) -> Result<bool> {
    let bytes = fs::read(src).with_context(|| format!("read binary {}", src.display()))?;
    atomic_write_file(dst, &bytes, MODE_EXECUTABLE)
}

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

pub fn remove_file_if_present(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("remove file {}", path.display())),
    }
}

pub fn remove_managed_file(target: &Path) -> Result<ManagedRemoveOutcome> {
    if !path_exists_or_symlink(target) {
        return Ok(ManagedRemoveOutcome::Missing);
    }

    if !is_managed_file(target)? {
        return Ok(ManagedRemoveOutcome::PreservedUnmanaged);
    }

    match fs::remove_file(target) {
        Ok(()) => Ok(ManagedRemoveOutcome::Removed),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(ManagedRemoveOutcome::Missing),
        Err(err) => Err(err).with_context(|| format!("remove managed file {}", target.display())),
    }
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

pub fn atomic_sync_dir(src: &Path, dst: &Path) -> Result<()> {
    atomic_sync_dir_with_rename(src, dst, |from, to| fs::rename(from, to))
}

fn backup_directory(
    dst: &Path,
    backup_parent: &Path,
    rename: &mut impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<PathBuf> {
    let previous = backup_parent.join("prev");
    if let Err(err) = rename(dst, &previous) {
        let _ = fs::remove_dir(backup_parent);
        return Err(err).with_context(|| {
            format!(
                "move existing {} to backup {}",
                dst.display(),
                previous.display()
            )
        });
    }
    Ok(previous)
}

fn atomic_sync_dir_with_rename<F>(src: &Path, dst: &Path, mut rename: F) -> Result<()>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    if !src.is_dir() {
        bail!("source directory does not exist: {}", src.display());
    }

    let existing_meta = match fs::symlink_metadata(dst) {
        Ok(meta) => Some(meta),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            return Err(err).with_context(|| format!("inspect destination {}", dst.display()));
        }
    };
    if let Some(meta) = &existing_meta
        && meta.file_type().is_symlink()
    {
        let target = fs::read_link(dst)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "<unreadable>".to_owned());
        bail!(
            "refusing to replace symlinked directory {} -> {target}; remove or unlink it manually first",
            dst.display()
        );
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

    if existing_meta.is_some() {
        let backup_parent = create_unique_temp_dir(parent, stem, "bak")?;
        let backup_prev = backup_directory(dst, &backup_parent, &mut rename)?;

        match rename(&staging, dst) {
            Ok(()) => {
                staging_guard.disarm();
                fs::remove_dir_all(&backup_parent).with_context(|| {
                    format!("remove backup directory {}", backup_parent.display())
                })?;
            }
            Err(swap_err) => match rename(&backup_prev, dst) {
                Ok(()) => {
                    let _ = fs::remove_dir_all(&backup_parent);
                    return Err(swap_err).with_context(|| {
                        format!(
                            "swap staged directory {} into {} (previous contents restored)",
                            staging.display(),
                            dst.display()
                        )
                    });
                }
                Err(rollback_err) => {
                    bail!(
                        "swap staged directory {} into {} failed ({swap_err}); \
                         rollback from {} also failed ({rollback_err}); \
                         previous contents preserved at {}",
                        staging.display(),
                        dst.display(),
                        backup_prev.display(),
                        backup_prev.display()
                    );
                }
            },
        }
    } else {
        rename(&staging, dst).with_context(|| {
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

#[must_use]
pub fn join_destdir(destdir: &Path, prefix: &Path) -> PathBuf {
    let stripped = prefix.strip_prefix("/").unwrap_or(prefix);
    if stripped.as_os_str().is_empty() {
        destdir.to_path_buf()
    } else {
        destdir.join(stripped)
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    fn sibling_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .expect("read parent dir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn atomic_sync_dir_initial_rename_failure_cleans_up_staging_and_backup_dirs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let src = temp.path().join("src");
        let parent = temp.path().join("dest");
        let dst = parent.join("extensions");
        fs::create_dir_all(&src).expect("create src");
        fs::write(src.join("new.luau"), "-- new\n").expect("write src file");
        fs::create_dir_all(&dst).expect("create dst");
        fs::write(dst.join("old.luau"), "-- old\n").expect("write dst file");

        let err = atomic_sync_dir_with_rename(&src, &dst, |_from, _to| {
            Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "simulated initial rename failure",
            ))
        })
        .expect_err("initial rename failure should error");
        assert!(err.to_string().contains("move existing"));
        assert_eq!(
            fs::read_to_string(dst.join("old.luau")).expect("original dst preserved"),
            "-- old\n"
        );
        assert_eq!(sibling_names(&parent), vec!["extensions".to_owned()]);
    }

    #[test]
    fn atomic_sync_dir_swap_failure_restores_dst_and_cleans_up_temp_dirs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let src = temp.path().join("src");
        let parent = temp.path().join("dest");
        let dst = parent.join("extensions");
        fs::create_dir_all(&src).expect("create src");
        fs::write(src.join("new.luau"), "-- new\n").expect("write src file");
        fs::create_dir_all(&dst).expect("create dst");
        fs::write(dst.join("old.luau"), "-- old\n").expect("write dst file");

        let mut call_index = 0usize;
        let err = atomic_sync_dir_with_rename(&src, &dst, |from, to| {
            call_index += 1;
            if call_index == 2 {
                return Err(io::Error::other("simulated swap failure"));
            }
            fs::rename(from, to)
        })
        .expect_err("swap failure should error");

        assert_eq!(call_index, 3, "expected backup, failed swap, and rollback");
        assert!(err.to_string().contains("swap staged directory"));
        assert_eq!(
            fs::read_to_string(dst.join("old.luau")).expect("dst rolled back"),
            "-- old\n"
        );
        assert!(!dst.join("new.luau").exists());
        assert_eq!(sibling_names(&parent), vec!["extensions".to_owned()]);
    }

    #[test]
    fn atomic_sync_dir_swap_and_rollback_double_failure_preserves_backup_prev() {
        let temp = tempfile::tempdir().expect("tempdir");
        let src = temp.path().join("src");
        let parent = temp.path().join("dest");
        let dst = parent.join("extensions");
        fs::create_dir_all(&src).expect("create src");
        fs::write(src.join("new.luau"), "-- new\n").expect("write src file");
        fs::create_dir_all(&dst).expect("create dst");
        fs::write(dst.join("old.luau"), "-- old\n").expect("write dst file");

        let mut call_index = 0usize;
        let mut recorded_backup_prev = None;
        let err = atomic_sync_dir_with_rename(&src, &dst, |from, to| {
            call_index += 1;
            match call_index {
                1 => {
                    recorded_backup_prev = Some(to.to_path_buf());
                    fs::rename(from, to)
                }
                2 => Err(io::Error::other("simulated swap failure")),
                3 => Err(io::Error::other("simulated rollback failure")),
                _ => unreachable!("unexpected rename call"),
            }
        })
        .expect_err("double failure should error");

        let backup_prev = recorded_backup_prev.expect("backup_prev path recorded");
        let msg = err.to_string();
        assert!(msg.contains("simulated swap failure"), "msg: {msg}");
        assert!(msg.contains("simulated rollback failure"), "msg: {msg}");
        assert!(
            msg.contains(&backup_prev.display().to_string()),
            "error must report preserved backup_prev path, got: {msg}"
        );
        assert_eq!(
            fs::read_to_string(backup_prev.join("old.luau")).expect("backup_prev intact"),
            "-- old\n"
        );
        let names = sibling_names(&parent);
        assert!(
            !names.iter().any(|name| name.contains(".tmp.")),
            "staging temp dir must still be cleaned up, got: {names:?}"
        );
        assert!(
            names.iter().any(|name| name.contains(".bak.")),
            "backup dir must be preserved on rollback failure, got: {names:?}"
        );
    }

    #[test]
    fn atomic_sync_dir_refuses_symlink_destination_and_is_managed_ignores_symlinks() {
        let temp = tempfile::tempdir().expect("tempdir");
        let src = temp.path().join("src");
        let real_dst = temp.path().join("real-dst");
        let link_dst = temp.path().join("link-dst");
        fs::create_dir_all(&src).expect("create src");
        fs::create_dir_all(&real_dst).expect("create real dst");
        fs::write(src.join("a.luau"), "-- a\n").expect("write src file");
        let managed = real_dst.join("unit.service");
        fs::write(&managed, format!("{MANAGED_MARKER}\n")).expect("write managed");
        symlink(&real_dst, &link_dst).expect("symlink dst");

        let err = atomic_sync_dir(&src, &link_dst).expect_err("symlink dst must be rejected");
        assert!(err.to_string().contains("symlinked directory"));
        assert!(
            fs::symlink_metadata(&link_dst)
                .expect("stat link")
                .file_type()
                .is_symlink()
        );

        let managed_link = temp.path().join("unit-link.service");
        symlink(&managed, &managed_link).expect("symlink managed file");
        assert!(!is_managed_file(&managed_link).expect("is_managed_file on symlink"));

        assert!(!remove_file_if_present(&temp.path().join("missing")).expect("remove missing"));
        assert!(remove_file_if_present(&managed_link).expect("remove symlink"));
        assert!(managed.exists(), "target file must remain untouched");
    }
}
