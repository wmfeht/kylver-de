// SPDX-License-Identifier: MIT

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
    out.extend(rest.split('/').filter(|s| !s.is_empty()));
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
    validate_write_path(real_path)?;
    let canon_home = canonical_home(xdg)?;
    let target_is_symlink = check_leaf(real_path, allow_owned_symlink)?;
    let (mut ancestor, trailing) = resolve_ancestor(real_path, target_is_symlink)?;
    if !ancestor.starts_with(&canon_home) {
        return Err(ServiceError::PermissionDenied(format!(
            "sync target `{}` resolves outside $HOME (`{}` -> `{}`)",
            real_path.display(),
            canon_home.display(),
            ancestor.display()
        )));
    }
    ancestor.extend(trailing.into_iter().rev());
    verify_canonical_path_allowed(&ancestor, &canon_home, xdg)
}

fn validate_write_path(real_path: &Path) -> Result<(), ServiceError> {
    if !real_path.is_absolute() {
        return Err(ServiceError::PermissionDenied(format!(
            "sync target `{}` must be an absolute path",
            real_path.display()
        )));
    }
    if real_path
        .components()
        .any(|comp| comp == Component::ParentDir)
    {
        return Err(ServiceError::PermissionDenied(format!(
            "sync target `{}` must not contain `..` traversal components",
            real_path.display()
        )));
    }

    Ok(())
}

fn canonical_home(xdg: &XdgEnv) -> Result<PathBuf, ServiceError> {
    let home = xdg.home.as_deref().ok_or_else(|| {
        ServiceError::Config("cannot verify sync write target: HOME is unset".to_owned())
    })?;
    fs::canonicalize(home).map_err(|err| {
        ServiceError::PermissionDenied(format!(
            "failed to canonicalize HOME `{}`: {err}",
            home.display()
        ))
    })
}

fn check_leaf(real_path: &Path, allow_owned_symlink: bool) -> Result<bool, ServiceError> {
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

    Ok(target_is_symlink)
}

fn resolve_ancestor(
    real_path: &Path,
    target_is_symlink: bool,
) -> Result<(PathBuf, Vec<std::ffi::OsString>), ServiceError> {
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

    Ok((canon_ancestor, trailing))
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
            out.extend(tail.into_iter().rev());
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
    let home_rel = home_relative_path(effective_canon, canon_home)?;
    if is_forbidden_sync_path(&home_rel) {
        return Err(ServiceError::PermissionDenied(format!(
            "sync target `{}` resolves into forbidden sensitive location `{home_rel}`",
            effective_canon.display()
        )));
    }
    exclude_kylver_dirs(effective_canon, xdg)
}

fn home_relative_path(effective_canon: &Path, canon_home: &Path) -> Result<String, ServiceError> {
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

    Ok(segments.join("/"))
}

fn exclude_kylver_dirs(effective_canon: &Path, xdg: &XdgEnv) -> Result<(), ServiceError> {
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

    let reader = SyncReader { canon_home, xdg };
    for raw_pattern in read_patterns {
        reader.read_pattern(raw_pattern, &mut out);
    }
    out
}

struct SyncReader<'a> {
    canon_home: PathBuf,
    xdg: &'a XdgEnv,
}

impl SyncReader<'_> {
    fn read_pattern(&self, raw_pattern: &str, out: &mut BTreeMap<String, String>) {
        let Ok(normalized) = normalize_sync_logical_path(raw_pattern, true) else {
            return;
        };
        if is_forbidden_sync_path(&normalized) {
            return;
        }

        if contains_glob_meta(&normalized) {
            self.read_glob(&normalized, out);
        } else if let Ok(path) = expand_normalized_anchor(&normalized, self.xdg) {
            self.read_into(normalized, &path, out);
        }
    }

    fn read_glob(&self, normalized: &str, out: &mut BTreeMap<String, String>) {
        let mut matched = Vec::new();
        self.expand_pattern(normalized, &mut matched);
        matched.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, path) in matched {
            if !is_forbidden_sync_path(&key) {
                self.read_into(key, &path, out);
            }
        }
    }

    fn read_into(&self, key: String, path: &Path, out: &mut BTreeMap<String, String>) {
        if let Some(content) = read_safe_bounded_file(path, &self.canon_home, self.xdg) {
            out.insert(key, content);
        }
    }

    fn expand_pattern(&self, normalized: &str, matched: &mut Vec<(String, PathBuf)>) {
        let Some((anchor, rest)) = split_anchor(normalized) else {
            return;
        };
        let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        let Some(first_glob_idx) = segments.iter().position(|seg| contains_glob_meta(seg)) else {
            return;
        };

        let prefix_rel = segments[..first_glob_idx].join("/");
        let prefix_logical = format!("{anchor}{prefix_rel}");
        if is_forbidden_sync_path(&prefix_logical) {
            return;
        }
        let Ok(prefix_real) = expand_normalized_anchor(&prefix_logical, self.xdg) else {
            return;
        };
        if !prefix_real.is_dir() {
            return;
        }

        self.expand_glob_recursive(
            (prefix_logical, prefix_real),
            &segments[first_glob_idx..],
            matched,
        );
    }

    fn expand_glob_recursive(
        &self,
        (dir_logical, dir_real): (String, PathBuf),
        remaining_patterns: &[&str],
        matched: &mut Vec<(String, PathBuf)>,
    ) {
        if matched.len() >= MAX_SYNC_READ_FILES_PER_PATTERN {
            return;
        }
        let Some((pat, rest)) = remaining_patterns.split_first() else {
            return;
        };

        let Some(children) = self.sorted_children(&dir_real) else {
            return;
        };

        for (name, child_path) in children {
            if matched.len() >= MAX_SYNC_READ_FILES_PER_PATTERN {
                break;
            }
            let Some(child_logical) = matching_child(&dir_logical, pat, &name) else {
                continue;
            };

            self.visit_match((child_logical, child_path), rest, matched);
        }
    }

    fn visit_match(
        &self,
        child: (String, PathBuf),
        rest: &[&str],
        matched: &mut Vec<(String, PathBuf)>,
    ) {
        if rest.is_empty() {
            matched.push(child);
        } else if child.1.is_dir() {
            self.expand_glob_recursive(child, rest, matched);
        }
    }

    fn sorted_children(&self, dir: &Path) -> Option<Vec<(String, PathBuf)>> {
        let canon = fs::canonicalize(dir).ok()?;
        verify_canonical_path_allowed(&canon, &self.canon_home, self.xdg).ok()?;
        let mut children: Vec<_> = fs::read_dir(canon)
            .ok()?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_owned();
                Some((name, entry.path()))
            })
            .collect();
        children.sort_by(|a, b| a.0.cmp(&b.0));
        Some(children)
    }
}

fn matching_child(dir: &str, pattern: &str, name: &str) -> Option<String> {
    if !glob_segment_matches(pattern, name) {
        return None;
    }
    let logical = format!("{dir}/{name}");
    (!is_forbidden_sync_path(&logical)).then_some(logical)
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
    [
        ANCHOR_CONFIG,
        ANCHOR_DATA,
        ANCHOR_CACHE,
        ANCHOR_STATE,
        ANCHOR_HOME,
    ]
    .into_iter()
    .find_map(|anchor| normalized.strip_prefix(anchor).map(|rest| (anchor, rest)))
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
        if p.get(pi) == Some(&'*') {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(width) = match_one(&p[pi..], t[ti]) {
            pi += width;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    p[pi..].iter().all(|&ch| ch == '*')
}

fn match_one(pat: &[char], ch: char) -> Option<usize> {
    let first = *pat.first()?;
    if first == '['
        && let Some((matched, width)) = match_char_class(pat, ch)
    {
        return matched.then_some(width);
    }
    (first == '?' || first == ch).then_some(1)
}

fn match_char_class(pat: &[char], ch: char) -> Option<(bool, usize)> {
    let negate = matches!(pat.get(1), Some('!' | '^'));
    let mut idx = 1 + usize::from(negate);
    let start = idx;
    let mut matched = false;
    while idx < pat.len() {
        if pat[idx] == ']' && idx > start {
            return Some((if negate { !matched } else { matched }, idx + 1));
        }
        if let [lo, '-', hi, ..] = &pat[idx..]
            && *hi != ']'
        {
            matched |= (*lo..=*hi).contains(&ch);
            idx += 3;
        } else {
            matched |= pat[idx] == ch;
            idx += 1;
        }
    }
    None
}
