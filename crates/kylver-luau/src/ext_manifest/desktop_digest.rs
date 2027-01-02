// SPDX-License-Identifier: MIT

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::LuauError;

const DIGEST_DOMAIN: &[u8] = b"kylver-desktop-pkg-v1\0";
const INCLUDED_EXTENSIONS: &[&str] = &["luau", "png", "jpg", "jpeg", "webp", "svg"];
pub const MAX_DIGEST_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_DIGEST_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

pub fn compute_package_digest(root: &Path) -> Result<String, LuauError> {
    let canonical_root = fs::canonicalize(root).map_err(|source| LuauError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let mut files = Vec::new();
    collect_files(&canonical_root, &canonical_root, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if !files.iter().any(|(rel, _)| rel == "manifest.toml") {
        return Err(invalid_err(
            &canonical_root,
            "package root is missing manifest.toml",
        ));
    }

    let mut hasher = Sha256::new();
    hasher.update(DIGEST_DOMAIN);
    hasher.update((files.len() as u64).to_le_bytes());
    let mut total_bytes = 0u64;
    for (rel, full_path) in files {
        let bytes = read_bounded(&canonical_root, &full_path, MAX_DIGEST_FILE_BYTES)?;
        total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        if total_bytes > MAX_DIGEST_TOTAL_BYTES {
            return Err(invalid_err(
                &canonical_root,
                format!("package exceeds maximum digest size ({MAX_DIGEST_TOTAL_BYTES} bytes)"),
            ));
        }
        hasher.update((rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn invalid_err(root: &Path, message: impl Into<String>) -> LuauError {
    LuauError::InvalidManifest {
        id: root.display().to_string(),
        message: message.into(),
    }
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
        let path = entry
            .map_err(|source| LuauError::Io {
                path: dir.to_path_buf(),
                source,
            })?
            .path();
        visit_entry(root, &path, out)?;
    }
    Ok(())
}

fn visit_entry(
    root: &Path,
    path: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), LuauError> {
    let meta = fs::symlink_metadata(path).map_err(|source| LuauError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.file_type().is_symlink() {
        let target = verify_contained_symlink(root, path)?;
        if !target.is_file() {
            return Err(invalid_err(
                root,
                format!("symlinks must target regular files: {}", path.display()),
            ));
        }
        return maybe_push_file(root, path, out);
    }
    if meta.is_dir() {
        return collect_files(root, path, out);
    }
    if meta.is_file() {
        return maybe_push_file(root, path, out);
    }
    Ok(())
}

pub(crate) fn verify_contained_symlink(root: &Path, path: &Path) -> Result<PathBuf, LuauError> {
    let resolved = fs::canonicalize(path).map_err(|_| {
        invalid_err(
            root,
            format!("dangling or unreadable symlink: {}", path.display()),
        )
    })?;
    if !resolved.starts_with(root) {
        return Err(invalid_err(
            root,
            format!("symlink escapes package root: {}", path.display()),
        ));
    }
    Ok(resolved)
}

pub(crate) fn relative_utf8_path(root: &Path, path: &Path) -> Result<String, LuauError> {
    let rel = path.strip_prefix(root).map_err(|_| {
        invalid_err(
            root,
            format!("path escaped package root: {}", path.display()),
        )
    })?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        let part = comp.as_os_str().to_str().ok_or_else(|| {
            invalid_err(
                root,
                format!("non-UTF-8 path in package: {}", path.display()),
            )
        })?;
        parts.push(part);
    }
    Ok(parts.join("/"))
}

pub(crate) fn read_bounded(root: &Path, path: &Path, limit: u64) -> Result<Vec<u8>, LuauError> {
    let file = File::open(path).map_err(|source| LuauError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut buf = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|source| LuauError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if buf.len() as u64 > limit {
        return Err(invalid_err(
            root,
            format!(
                "file '{}' exceeds size limit ({limit} bytes)",
                path.display()
            ),
        ));
    }
    Ok(buf)
}

fn maybe_push_file(
    root: &Path,
    path: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), LuauError> {
    let rel_str = relative_utf8_path(root, path)?;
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
