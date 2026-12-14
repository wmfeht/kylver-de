//! Execution-time filesystem sandbox, anchored XDG path expansion, symlink escape prevention,
//! and bounded non-blocking regular-file reads for external sync plugins.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use kylver_luau::{is_forbidden_sync_path, normalize_sync_logical_path};
use kylver_tokens::XdgEnv;

use crate::ServiceError;

/// Maximum UTF-8 byte size permitted when preloading a single `permissions.reads` file (512 KiB).
pub const MAX_SYNC_READ_BYTES: usize = 512 * 1024;

/// Maximum byte size permitted when reading a target config or backup file during sync/revert
/// (4 MiB).
pub const MAX_SYNC_TARGET_READ_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of files expanded from a single glob pattern in `permissions.reads`.
pub const MAX_SYNC_READ_FILES_PER_PATTERN: usize = 32;

const ANCHOR_CONFIG: &str = "$XDG_CONFIG_HOME/";
const ANCHOR_DATA: &str = "$XDG_DATA_HOME/";
const ANCHOR_CACHE: &str = "$XDG_CACHE_HOME/";
const ANCHOR_STATE: &str = "$XDG_STATE_HOME/";
const ANCHOR_HOME: &str = "$HOME/";

/// Expands an anchored logical sync path (`$XDG_CONFIG_HOME/...`, `$XDG_DATA_HOME/...`,
/// `$XDG_CACHE_HOME/...`, `$XDG_STATE_HOME/...`, or `$HOME/.<dotfile>`) into a host [`PathBuf`]
/// after strictly normalizing via [`normalize_sync_logical_path`] and rejecting forbidden
/// sensitive subpaths via [`is_forbidden_sync_path`].
///
/// # Errors
/// Returns [`ServiceError::PermissionDenied`] if the path is malformed, unanchored, traverses
/// upward, contains globs, or targets a forbidden sensitive location, or [`ServiceError::Config`]
/// if the required XDG/home directory is not configured in `xdg`.
pub fn expand_sync_path(logical: &str, xdg: &XdgEnv) -> Result<PathBuf, ServiceError> {
    let normalized = normalize_sync_logical_path(logical, false)
        .map_err(|reason| ServiceError::PermissionDenied(format!("unsafe sync path: {reason}")))?;
    if is_forbidden_sync_path(&normalized) {
        return Err(ServiceError::PermissionDenied(format!(
            "sync path `{logical}` targets a forbidden sensitive location"
        )));
    }
    expand_normalized_anchor(&normalized, xdg)
}

fn expand_normalized_anchor(normalized: &str, xdg: &XdgEnv) -> Result<PathBuf, ServiceError> {
    let (base, rest) = if let Some(rest) = normalized.strip_prefix(ANCHOR_CONFIG) {
        let base = xdg.config_home().ok_or_else(|| {
            ServiceError::Config("cannot expand $XDG_CONFIG_HOME: HOME is unset".to_owned())
        })?;
        (base, rest)
    } else if let Some(rest) = normalized.strip_prefix(ANCHOR_DATA) {
        let base = xdg.data_home().ok_or_else(|| {
            ServiceError::Config("cannot expand $XDG_DATA_HOME: HOME is unset".to_owned())
        })?;
        (base, rest)
    } else if let Some(rest) = normalized.strip_prefix(ANCHOR_CACHE) {
        let base = xdg.cache_home().ok_or_else(|| {
            ServiceError::Config("cannot expand $XDG_CACHE_HOME: HOME is unset".to_owned())
        })?;
        (base, rest)
    } else if let Some(rest) = normalized.strip_prefix(ANCHOR_STATE) {
        let base = xdg.state_home().ok_or_else(|| {
            ServiceError::Config("cannot expand $XDG_STATE_HOME: HOME is unset".to_owned())
        })?;
        (base, rest)
    } else if let Some(rest) = normalized.strip_prefix(ANCHOR_HOME) {
        let base = xdg
            .home
            .clone()
            .ok_or_else(|| ServiceError::Config("cannot expand $HOME: HOME is unset".to_owned()))?;
        (base, rest)
    } else {
        return Err(ServiceError::PermissionDenied(format!(
            "sync path `{normalized}` does not begin with a recognized user anchor"
        )));
    };

    let mut out = base;
    for segment in rest.split('/').filter(|s| !s.is_empty()) {
        out.push(segment);
    }
    Ok(out)
}

/// Opens `path` non-blockingly (`O_NONBLOCK | O_NOFOLLOW` on Unix), verifies the opened
/// descriptor is a regular file (rejecting FIFOs, sockets, devices, directories, and symlinks),
/// and reads at most `max_bytes`.
///
/// Returns `Ok(None)` when `path` does not exist.
///
/// # Errors
/// Returns [`ServiceError::PermissionDenied`] if `path` is a symlink or non-regular file (such as
/// a FIFO), [`ServiceError::Config`] if the file exceeds `max_bytes`, or [`ServiceError::Io`] on
/// other OS errors.
pub fn read_regular_file_bounded_optional(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, ServiceError> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }

    let file = match opts.open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            return Err(ServiceError::PermissionDenied(format!(
                "refusing to read symlink `{}`",
                path.display()
            )));
        }
        Err(err) => return Err(ServiceError::Io(err)),
    };

    let fd_meta = file.metadata()?;
    if !fd_meta.file_type().is_file() {
        return Err(ServiceError::PermissionDenied(format!(
            "refusing to read non-regular file `{}`",
            path.display()
        )));
    }

    let mut buf = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    file.take(limit).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(ServiceError::Config(format!(
            "file `{}` exceeds maximum bounded read size of {max_bytes} bytes",
            path.display()
        )));
    }
    Ok(Some(buf))
}

/// Non-blocking, non-symlink, regular-file bounded read (identical to
/// [`read_regular_file_bounded_optional`] except missing files return an I/O `NotFound` error).
///
/// # Errors
/// Returns [`ServiceError::Io`] (`NotFound`), [`ServiceError::PermissionDenied`], or
/// [`ServiceError::Config`] on failure.
pub fn read_regular_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, ServiceError> {
    read_regular_file_bounded_optional(path, max_bytes)?.ok_or_else(|| {
        ServiceError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file not found: `{}`", path.display()),
        ))
    })
}

/// Verifies at execution time that `real_path` is safe to write, patch, remove, or symlink:
///
/// 1. Canonicalizes `$HOME` (`xdg.home`) and the nearest existing ancestor of `real_path`.
/// 2. Rejects any path whose canonical ancestor escapes canonical `$HOME`.
/// 3. Rejects writing directly to `$HOME` or inside any forbidden sensitive subpath (`.ssh`,
///    `.gnupg`, `.config/kylver`, `.config/systemd`, `.local/bin`, etc.) or inside
///    `$XDG_CONFIG_HOME/kylver`, `$XDG_DATA_HOME/kylver`, or `$XDG_STATE_HOME/kylver`.
/// 4. If `real_path` itself exists and is a symlink (including dangling symlinks), rejects unless
///    `allow_owned_symlink` is `true` so symlink-following attacks cannot redirect writes.
///
/// # Errors
/// Returns [`ServiceError::PermissionDenied`] on any containment, symlink, or denylist violation,
/// or [`ServiceError::Config`] / [`ServiceError::Io`] if `$HOME` is unset or cannot be resolved.
pub fn verify_safe_write_target(
    real_path: &Path,
    xdg: &XdgEnv,
    allow_owned_symlink: bool,
) -> Result<(), ServiceError> {
    if !real_path.is_absolute() {
        return Err(ServiceError::PermissionDenied(format!(
            "sync target `{}` must be an absolute path",
            real_path.display()
        )));
    }
    for comp in real_path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(ServiceError::PermissionDenied(format!(
                "sync target `{}` must not contain `..` traversal components",
                real_path.display()
            )));
        }
    }

    let home = xdg.home.as_deref().ok_or_else(|| {
        ServiceError::Config("cannot verify sync write target: HOME is unset".to_owned())
    })?;
    let canon_home = fs::canonicalize(home).map_err(|err| {
        ServiceError::PermissionDenied(format!(
            "failed to canonicalize HOME `{}`: {err}",
            home.display()
        ))
    })?;

    // Reject symlinks at the target leaf itself (live or dangling) unless explicitly allowed for a
    // Kylver-owned symlink.
    let target_is_symlink = match fs::symlink_metadata(real_path) {
        Ok(meta) => meta.file_type().is_symlink(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(ServiceError::Io(err)),
    };
    if target_is_symlink && !allow_owned_symlink {
        return Err(ServiceError::PermissionDenied(format!(
            "refusing to write through symlink `{}`",
            real_path.display()
        )));
    }

    // Walk up from `real_path` (or its parent when `target_is_symlink` is allowed) to locate the
    // nearest existing ancestor and collect trailing non-existent components.
    let probe_start = if target_is_symlink {
        real_path.parent().ok_or_else(|| {
            ServiceError::PermissionDenied(format!(
                "symlink target `{}` has no parent directory",
                real_path.display()
            ))
        })?
    } else {
        real_path
    };

    let mut trailing: Vec<std::ffi::OsString> = Vec::new();
    if target_is_symlink && let Some(name) = real_path.file_name() {
        trailing.push(name.to_os_string());
    }

    let mut cursor = probe_start;
    let canon_ancestor = loop {
        match fs::symlink_metadata(cursor) {
            Ok(_) => {
                let canon = fs::canonicalize(cursor).map_err(|err| {
                    ServiceError::PermissionDenied(format!(
                        "failed to canonicalize ancestor `{}`: {err}",
                        cursor.display()
                    ))
                })?;
                break canon;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let name = cursor.file_name().ok_or_else(|| {
                    ServiceError::PermissionDenied(format!(
                        "sync target `{}` has no existing ancestor",
                        real_path.display()
                    ))
                })?;
                trailing.push(name.to_os_string());
                cursor = cursor.parent().ok_or_else(|| {
                    ServiceError::PermissionDenied(format!(
                        "sync target `{}` escaped filesystem root",
                        real_path.display()
                    ))
                })?;
            }
            Err(err) => return Err(ServiceError::Io(err)),
        }
    };

    if !canon_ancestor.starts_with(&canon_home) {
        return Err(ServiceError::PermissionDenied(format!(
            "sync target `{}` resolves outside $HOME (`{}` -> `{}`)",
            real_path.display(),
            canon_home.display(),
            canon_ancestor.display()
        )));
    }

    let mut effective_canon = canon_ancestor;
    for part in trailing.into_iter().rev() {
        effective_canon.push(part);
    }

    verify_canonical_path_allowed(&effective_canon, &canon_home, xdg)
}

fn canonicalize_with_tail(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cursor = path;
    while let Some(name) = cursor.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            break;
        };
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let mut out = canon_parent;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        cursor = parent;
    }
    path.to_path_buf()
}

fn verify_canonical_path_allowed(
    effective_canon: &Path,
    canon_home: &Path,
    xdg: &XdgEnv,
) -> Result<(), ServiceError> {
    let rel = effective_canon.strip_prefix(canon_home).map_err(|_| {
        ServiceError::PermissionDenied(format!(
            "canonical sync target `{}` lies outside $HOME `{}`",
            effective_canon.display(),
            canon_home.display()
        ))
    })?;

    if rel.as_os_str().is_empty() {
        return Err(ServiceError::PermissionDenied(
            "refusing to target $HOME directory directly".to_owned(),
        ));
    }

    let mut segments = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => {
                let text = s.to_str().ok_or_else(|| {
                    ServiceError::PermissionDenied(format!(
                        "sync target `{}` contains non-UTF-8 path components",
                        effective_canon.display()
                    ))
                })?;
                segments.push(text);
            }
            _ => {
                return Err(ServiceError::PermissionDenied(format!(
                    "sync target `{}` contains invalid path components",
                    effective_canon.display()
                )));
            }
        }
    }

    let home_rel = segments.join("/");
    if is_forbidden_sync_path(&home_rel) {
        return Err(ServiceError::PermissionDenied(format!(
            "sync target `{}` resolves into forbidden sensitive location `{home_rel}`",
            effective_canon.display()
        )));
    }

    // Defense-in-depth: unconditionally block Kylver's own config, data, and state directories
    // even when `$XDG_*_HOME` is customized away from standard `.config`/`.local/*` names.
    for (label, protected_opt) in [
        ("config", xdg.kylver_config_dir()),
        ("data", xdg.kylver_data_home_dir()),
        ("state", xdg.kylver_state_dir()),
    ] {
        if let Some(protected_dir) = protected_opt {
            let canon_protected = canonicalize_with_tail(&protected_dir);
            if effective_canon == canon_protected || effective_canon.starts_with(&canon_protected) {
                return Err(ServiceError::PermissionDenied(format!(
                    "sync target `{}` resolves inside Kylver's own {label} directory",
                    effective_canon.display()
                )));
            }
        }
    }

    Ok(())
}

/// Resolves and verifies the destination target of a [`kylver_luau::SyncOp::Symlink`] operation.
///
/// Accepts either an anchored path (`$XDG_*_HOME/...` or `$HOME/.<dotfile>`) or a safe relative
/// path (no leading `/`, no `..`) resolved against `link_real_path.parent()`.
///
/// # Errors
/// Returns [`ServiceError::PermissionDenied`] if the symlink destination escapes `$HOME` or
/// targets a forbidden sensitive subpath.
pub fn resolve_safe_symlink_destination(
    link_real_path: &Path,
    raw_target: &str,
    xdg: &XdgEnv,
) -> Result<PathBuf, ServiceError> {
    if raw_target.is_empty() || raw_target.contains('\0') {
        return Err(ServiceError::PermissionDenied(
            "symlink target must be non-empty and free of NUL bytes".to_owned(),
        ));
    }
    if raw_target.starts_with('$') {
        let expanded = expand_sync_path(raw_target, xdg)?;
        verify_safe_write_target(&expanded, xdg, false)?;
        return Ok(expanded);
    }

    let target_path = Path::new(raw_target);
    if target_path.is_absolute() {
        return Err(ServiceError::PermissionDenied(format!(
            "symlink target `{raw_target}` must not be a raw absolute path"
        )));
    }
    for comp in target_path.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(ServiceError::PermissionDenied(format!(
                "symlink target `{raw_target}` must not contain `..` traversal"
            )));
        }
    }

    let parent = link_real_path.parent().ok_or_else(|| {
        ServiceError::PermissionDenied(format!(
            "symlink `{}` has no parent directory",
            link_real_path.display()
        ))
    })?;
    let resolved = parent.join(target_path);
    verify_safe_write_target(&resolved, xdg, false)?;
    Ok(PathBuf::from(raw_target))
}

/// Safely reads all existing files matching `read_patterns` (`manifest.permissions.reads`) into a
/// map keyed by normalized logical anchored path.
///
/// Supports both exact paths and bounded globs within declared non-forbidden subdirectories,
/// re-verifies every expanded real path against `$HOME` containment and the sensitive denylist,
/// opens files non-blockingly to avoid FIFO hangs, verifies regular-file descriptors, and bounds
/// each read strictly to [`MAX_SYNC_READ_BYTES`] (512 KiB). Missing, non-regular, oversized, or
/// forbidden files are omitted cleanly without failing sync execution.
#[must_use]
pub fn read_allowed_sync_files(read_patterns: &[String], xdg: &XdgEnv) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(home) = xdg.home.as_deref() else {
        return out;
    };
    let Ok(canon_home) = fs::canonicalize(home) else {
        return out;
    };

    for raw_pattern in read_patterns {
        let Ok(normalized) = normalize_sync_logical_path(raw_pattern, true) else {
            continue;
        };
        if is_forbidden_sync_path(&normalized) {
            continue;
        }

        if !contains_glob_meta(&normalized) {
            if let Ok(real_path) = expand_normalized_anchor(&normalized, xdg)
                && let Some(content) = read_safe_bounded_file(&real_path, &canon_home, xdg)
            {
                out.insert(normalized, content);
            }
            continue;
        }

        let Some((anchor, rest)) = split_anchor(&normalized) else {
            continue;
        };
        let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        let Some(first_glob_idx) = segments.iter().position(|seg| contains_glob_meta(seg)) else {
            continue;
        };

        let prefix_rel = segments[..first_glob_idx].join("/");
        let prefix_logical = format!("{anchor}{prefix_rel}");
        if is_forbidden_sync_path(&prefix_logical) {
            continue;
        }
        let Ok(prefix_real) = expand_normalized_anchor(&prefix_logical, xdg) else {
            continue;
        };
        if !prefix_real.is_dir() {
            continue;
        }

        let mut matched: Vec<(String, PathBuf)> = Vec::new();
        expand_glob_recursive(
            &prefix_real,
            &prefix_logical,
            &segments[first_glob_idx..],
            &canon_home,
            xdg,
            &mut matched,
        );
        matched.sort_by(|a, b| a.0.cmp(&b.0));

        for (logical_key, real_path) in matched {
            if is_forbidden_sync_path(&logical_key) {
                continue;
            }
            if let Some(content) = read_safe_bounded_file(&real_path, &canon_home, xdg) {
                out.insert(logical_key, content);
            }
        }
    }

    out
}

fn expand_glob_recursive(
    dir_real: &Path,
    dir_logical: &str,
    remaining_patterns: &[&str],
    canon_home: &Path,
    xdg: &XdgEnv,
    matched: &mut Vec<(String, PathBuf)>,
) {
    if matched.len() >= MAX_SYNC_READ_FILES_PER_PATTERN || remaining_patterns.is_empty() {
        return;
    }

    let Ok(canon_dir) = fs::canonicalize(dir_real) else {
        return;
    };
    if verify_canonical_path_allowed(&canon_dir, canon_home, xdg).is_err() {
        return;
    }

    let Ok(entries) = fs::read_dir(&canon_dir) else {
        return;
    };
    let mut children: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            Some((name, entry.path()))
        })
        .collect();
    children.sort_by(|a, b| a.0.cmp(&b.0));

    let pat = remaining_patterns[0];
    let rest = &remaining_patterns[1..];

    for (name, child_path) in children {
        if matched.len() >= MAX_SYNC_READ_FILES_PER_PATTERN {
            break;
        }
        if !glob_segment_matches(pat, &name) {
            continue;
        }
        let child_logical = format!("{dir_logical}/{name}");
        if is_forbidden_sync_path(&child_logical) {
            continue;
        }

        if rest.is_empty() {
            matched.push((child_logical, child_path));
        } else if child_path.is_dir() {
            expand_glob_recursive(&child_path, &child_logical, rest, canon_home, xdg, matched);
        }
    }
}

fn read_safe_bounded_file(path: &Path, canon_home: &Path, xdg: &XdgEnv) -> Option<String> {
    let sym_meta = fs::symlink_metadata(path).ok()?;
    if !sym_meta.file_type().is_file() && !sym_meta.file_type().is_symlink() {
        return None;
    }

    let canon = fs::canonicalize(path).ok()?;
    verify_canonical_path_allowed(&canon, canon_home, xdg).ok()?;

    let bytes = match read_regular_file_bounded_optional(&canon, MAX_SYNC_READ_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return None,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "skipping unreadable or oversized sync read file"
            );
            return None;
        }
    };

    String::from_utf8(bytes).ok()
}

fn split_anchor(normalized: &str) -> Option<(&'static str, &str)> {
    for anchor in [
        ANCHOR_CONFIG,
        ANCHOR_DATA,
        ANCHOR_CACHE,
        ANCHOR_STATE,
        ANCHOR_HOME,
    ] {
        if let Some(rest) = normalized.strip_prefix(anchor) {
            return Some((anchor, rest));
        }
    }
    None
}

fn contains_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '[', ']'])
}

/// Pure-Rust single-segment glob matcher supporting `*`, `?`, and `[...]` character classes.
fn glob_segment_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_chars(&p, &t)
}

fn glob_match_chars(p: &[char], t: &[char]) -> bool {
    let mut pi = 0;
    let mut ti = 0;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, next_pi)) = match_char_class(&p[pi..], t[ti]) {
                if matched {
                    pi += next_pi;
                    ti += 1;
                    continue;
                }
            } else if p[pi] == t[ti] {
                pi += 1;
                ti += 1;
                continue;
            }
            if let Some(sp) = star_pi {
                pi = sp + 1;
                star_ti += 1;
                ti = star_ti;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_char_class(pat: &[char], ch: char) -> Option<(bool, usize)> {
    if pat.first() != Some(&'[') {
        return None;
    }
    let mut idx = 1;
    let negate = if idx < pat.len() && (pat[idx] == '!' || pat[idx] == '^') {
        idx += 1;
        true
    } else {
        false
    };
    let start = idx;
    let mut matched = false;
    while idx < pat.len() {
        if pat[idx] == ']' && idx > start {
            return Some((if negate { !matched } else { matched }, idx + 1));
        }
        if idx + 2 < pat.len() && pat[idx + 1] == '-' && pat[idx + 2] != ']' {
            let lo = pat[idx];
            let hi = pat[idx + 2];
            if lo <= ch && ch <= hi {
                matched = true;
            }
            idx += 3;
        } else {
            if pat[idx] == ch {
                matched = true;
            }
            idx += 1;
        }
    }
    None
}
