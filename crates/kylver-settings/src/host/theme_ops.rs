// SPDX-License-Identifier: MIT

//! Non-destructive theme editing and atomic config writes.

use std::fs;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Performs non-destructive copy-on-edit for a theme `.toml` file.
///
/// - If `source_path` is already located inside `user_themes_dir`, returns `(source_path, false)`
///   without touching disk.
/// - Otherwise (for example a system theme under `/usr/share/kylver/themes/<name>.toml`), ensures
///   `user_themes_dir` exists and copies `source_path` to `user_themes_dir/<filename>` **only** if
///   the user copy does not already exist, returning `(dest, true)` when a new copy was created or
///   `(dest, false)` when an existing user file was preserved untouched.
///
/// # Errors
/// Returns a human-readable error if `source_path` is not a regular `.toml` file, `user_themes_dir`
/// is invalid or a symlink, or filesystem I/O fails.
pub fn copy_theme_file_on_edit(
    source_path: &Path,
    user_themes_dir: &Path,
) -> Result<(PathBuf, bool), String> {
    if user_themes_dir.as_os_str().is_empty() {
        return Err("User themes directory path is empty".to_owned());
    }

    let file_name = theme_file_name(source_path)?;
    validate_themes_dir(user_themes_dir)?;
    let already_in_user_dir = source_path.parent().is_some_and(|parent| {
        parent == user_themes_dir
            || matches!(
                (fs::canonicalize(parent), fs::canonicalize(user_themes_dir)),
                (Ok(a), Ok(b)) if a == b
            )
    });
    if already_in_user_dir {
        return Ok((source_path.to_path_buf(), false));
    }

    prepare_copy(source_path, user_themes_dir)?;
    let dest = user_themes_dir.join(file_name);
    if has_user_copy(&dest)? {
        return Ok((dest, false));
    }
    install_copy(source_path, user_themes_dir, file_name, dest)
}

fn theme_file_name(source_path: &Path) -> Result<&str, String> {
    source_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.contains(['/', '\\']) && name.to_ascii_lowercase().ends_with(".toml"))
        .ok_or_else(|| {
            format!(
                "Theme path must refer to a `.toml` file: {}",
                source_path.display()
            )
        })
}

fn validate_themes_dir(user_themes_dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(user_themes_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!(
                    "User themes path is not a regular directory: {}",
                    user_themes_dir.display()
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "Could not inspect user themes directory {}: {err}",
                user_themes_dir.display()
            ));
        }
    }

    Ok(())
}

fn prepare_copy(source_path: &Path, user_themes_dir: &Path) -> Result<(), String> {
    let src_meta = fs::symlink_metadata(source_path).map_err(|err| {
        format!(
            "Could not inspect source theme {}: {err}",
            source_path.display()
        )
    })?;
    if !src_meta.file_type().is_file() {
        return Err(format!(
            "Source theme is not a regular file: {}",
            source_path.display()
        ));
    }

    fs::create_dir_all(user_themes_dir).map_err(|err| {
        format!(
            "Could not create user themes directory {}: {err}",
            user_themes_dir.display()
        )
    })
}

fn has_user_copy(dest: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(dest) {
        Ok(meta) if meta.file_type().is_file() => Ok(true),
        Ok(_) => Err(format!(
            "Refusing to overwrite non-regular path at {}",
            dest.display()
        )),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!(
            "Could not inspect destination theme {}: {err}",
            dest.display()
        )),
    }
}

fn install_copy(
    source_path: &Path,
    user_themes_dir: &Path,
    file_name: &str,
    dest: PathBuf,
) -> Result<(PathBuf, bool), String> {
    static COPY_COUNTER: AtomicU64 = AtomicU64::new(0);
    let bytes = fs::read(source_path).map_err(|err| {
        format!(
            "Could not read source theme {}: {err}",
            source_path.display()
        )
    })?;

    let seq = COPY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = user_themes_dir.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));

    let write_res = write_new(&tmp, &bytes);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Could not write temporary theme copy {}: {err}",
            tmp.display()
        ));
    }

    match fs::hard_link(&tmp, &dest) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok((dest, true))
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            match fs::symlink_metadata(&dest) {
                Ok(meta) if meta.file_type().is_file() => Ok((dest, false)),
                _ => Err(format!(
                    "Refusing to use non-regular path at {}",
                    dest.display()
                )),
            }
        }
        Err(_) => match fs::rename(&tmp, &dest) {
            Ok(()) => Ok((dest, true)),
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                Err(format!(
                    "Could not install user theme copy {}: {err}",
                    dest.display()
                ))
            }
        },
    }
}

fn write_new(tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
}
pub(super) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|err| {
        format!(
            "Could not create config directory {}: {err}",
            parent.display()
        )
    })?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let seq = WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = write_new(&tmp, bytes);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Could not write temporary file {}: {err}",
            tmp.display()
        ));
    }

    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Could not atomically replace {}: {err}",
            path.display()
        ));
    }
    Ok(())
}
