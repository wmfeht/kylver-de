// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::LuauError;

const DIGEST_DOMAIN: &[u8] = b"kylver-desktop-pkg-v1\0";
const INCLUDED_EXTENSIONS: &[&str] = &["luau", "png", "jpg", "jpeg", "webp", "svg"];

pub fn compute_package_digest(root: &Path) -> Result<String, LuauError> {
    let canonical_root = fs::canonicalize(root).map_err(|source| LuauError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let mut files = Vec::new();
    collect_files(&canonical_root, &canonical_root, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if !files.iter().any(|(rel, _)| rel == "manifest.toml") {
        return Err(LuauError::InvalidManifest {
            id: canonical_root.display().to_string(),
            message: "package root is missing manifest.toml".to_owned(),
        });
    }

    let mut hasher = Sha256::new();
    hasher.update(DIGEST_DOMAIN);
    hasher.update((files.len() as u64).to_le_bytes());
    for (rel, full_path) in files {
        let bytes = fs::read(&full_path).map_err(|source| LuauError::Io {
            path: full_path.clone(),
            source,
        })?;
        hasher.update((rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), LuauError> {
    let entries = fs::read_dir(dir).map_err(|source| LuauError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| LuauError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|source| LuauError::Io {
            path: path.clone(),
            source,
        })?;
        if meta.file_type().is_symlink() {
            let target = verify_contained_symlink(root, &path)?;
            if target.is_dir() {
                return Err(LuauError::InvalidManifest {
                    id: root.display().to_string(),
                    message: format!("directory symlinks are not allowed: {}", path.display()),
                });
            }
            maybe_push_file(root, &path, out)?;
        } else if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            maybe_push_file(root, &path, out)?;
        }
    }
    Ok(())
}

pub(crate) fn verify_contained_symlink(root: &Path, path: &Path) -> Result<PathBuf, LuauError> {
    let resolved = fs::canonicalize(path).map_err(|_| LuauError::InvalidManifest {
        id: root.display().to_string(),
        message: format!("dangling or unreadable symlink: {}", path.display()),
    })?;
    if !resolved.starts_with(root) {
        return Err(LuauError::InvalidManifest {
            id: root.display().to_string(),
            message: format!("symlink escapes package root: {}", path.display()),
        });
    }
    Ok(resolved)
}

fn maybe_push_file(
    root: &Path,
    path: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), LuauError> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| LuauError::InvalidManifest {
            id: root.display().to_string(),
            message: format!("path escaped package root: {}", path.display()),
        })?;
    let rel_str = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    let include = rel_str == "manifest.toml"
        || path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                INCLUDED_EXTENSIONS
                    .iter()
                    .any(|allowed| ext.eq_ignore_ascii_case(allowed))
            });
    if include {
        out.push((rel_str, path.to_path_buf()));
    }
    Ok(())
}
