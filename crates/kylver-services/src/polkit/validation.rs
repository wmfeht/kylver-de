// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use zbus::zvariant::OwnedValue;

use super::{
    DEFAULT_POLKIT_HELPER_PATH, DEFAULT_POLKIT_HELPER_SOCKET, POLKIT_HELPER_CANDIDATE_PATHS,
    POLKIT_HELPER_ENV_VAR, PolkitIdentity, ServiceError,
};

fn is_empty_or_flag(value: &str) -> bool {
    value.is_empty() || value.starts_with('-')
}

fn is_control(c: char) -> bool {
    c == '\0' || c.is_control()
}

fn is_control_or_space(c: char) -> bool {
    is_control(c) || c.is_whitespace()
}

fn has_invalid_segments(rel: &str) -> bool {
    rel.is_empty()
        || rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

/// Validates an absolute helper executable path override, rejecting empty/whitespace-only values,
/// relative paths, NUL/control characters, empty segments (`//`), and `.` / `..` traversal
/// segments.
fn is_valid_helper_override(raw: &str) -> bool {
    if raw.trim().is_empty() || raw.chars().any(is_control) {
        return false;
    }
    raw.strip_prefix('/')
        .is_some_and(|rel| !has_invalid_segments(rel))
}

/// Resolves the `polkit-agent-helper-1` binary path across Linux distributions.
///
/// Resolution order:
/// 1. `KYLVER_POLKIT_HELPER` environment variable (validated non-empty absolute path without
///    traversal or control characters).
/// 2. `/usr/lib/polkit-1/polkit-agent-helper-1` (Arch, Debian/Ubuntu, openSUSE).
/// 3. `/usr/libexec/polkit-agent-helper-1` (Fedora, RHEL, NixOS, Gentoo).
/// 4. `/usr/lib/x86_64-linux-gnu/polkit-1/polkit-agent-helper-1` (Debian/Ubuntu multiarch x86_64).
/// 5. `/usr/lib/aarch64-linux-gnu/polkit-1/polkit-agent-helper-1` (Debian/Ubuntu multiarch aarch64).
/// 6. Fallback default [`DEFAULT_POLKIT_HELPER_PATH`].
#[must_use]
pub fn resolve_polkit_helper_path() -> PathBuf {
    let env_override = std::env::var(POLKIT_HELPER_ENV_VAR).ok();
    let candidates: Vec<&Path> = POLKIT_HELPER_CANDIDATE_PATHS
        .iter()
        .map(Path::new)
        .collect();
    resolve_polkit_helper_path_with(env_override.as_deref(), &candidates)
}

/// Pure helper implementing [`resolve_polkit_helper_path`] with explicit environment override and
/// candidate path list (enabling deterministic unit tests without mutating process environment).
#[must_use]
pub fn resolve_polkit_helper_path_with(
    env_override: Option<&str>,
    candidates: &[&Path],
) -> PathBuf {
    if let Some(raw) = env_override
        && is_valid_helper_override(raw)
    {
        return PathBuf::from(raw);
    }
    for candidate in candidates {
        if candidate.is_file() {
            return (*candidate).to_path_buf();
        }
    }
    PathBuf::from(DEFAULT_POLKIT_HELPER_PATH)
}

pub(super) fn resolve_polkit_helper_defaults() -> (PathBuf, Option<PathBuf>) {
    let env_override = std::env::var(POLKIT_HELPER_ENV_VAR).ok();
    let candidates: Vec<&Path> = POLKIT_HELPER_CANDIDATE_PATHS
        .iter()
        .map(Path::new)
        .collect();
    resolve_polkit_helper_defaults_with(env_override.as_deref(), &candidates)
}

pub(super) fn resolve_polkit_helper_defaults_with(
    env_override: Option<&str>,
    candidates: &[&Path],
) -> (PathBuf, Option<PathBuf>) {
    let has_override = env_override.is_some_and(is_valid_helper_override);
    let program = resolve_polkit_helper_path_with(env_override, candidates);
    // An explicit KYLVER_POLKIT_HELPER override bypasses the systemd socket so the selected binary runs.
    let socket = (!has_override).then(|| PathBuf::from(DEFAULT_POLKIT_HELPER_SOCKET));
    (program, socket)
}

fn validate_device_characters(device: &str) -> Result<(), ServiceError> {
    if device.chars().any(is_control_or_space) {
        return Err(ServiceError::InvalidArgs(
            "block device path contains invalid whitespace or control characters".to_owned(),
        ));
    }
    if !device
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '+'))
    {
        return Err(ServiceError::InvalidArgs(format!(
            "block device path contains unsupported characters: {device}"
        )));
    }
    Ok(())
}

/// Validates a block device path for `udisksctl unlock`, rejecting empty values, flag-like
/// leading dashes, non-`/dev/` paths, empty/`.`/`..` raw path segments, whitespace, NUL, or
/// control characters.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `device` fails validation.
pub fn validate_block_device_path(device: &str) -> Result<&str, ServiceError> {
    if device.is_empty() {
        return Err(ServiceError::InvalidArgs(
            "block device path cannot be empty".to_owned(),
        ));
    }
    if device.starts_with('-') {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid block device path (leading dash): {device}"
        )));
    }
    if !device.starts_with("/dev/") || device.len() <= "/dev/".len() {
        return Err(ServiceError::InvalidArgs(format!(
            "block device path must be under /dev/: {device}"
        )));
    }
    validate_device_characters(device)?;
    if has_invalid_segments(&device["/dev/".len()..]) {
        return Err(ServiceError::InvalidArgs(format!(
            "block device path must not contain empty or traversal segments: {device}"
        )));
    }
    Ok(device)
}

/// Validates a PolicyKit1 authentication cookie (non-empty and free of newlines or NUL).
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `cookie` is invalid.
pub fn validate_polkit_cookie(cookie: &str) -> Result<&str, ServiceError> {
    if cookie.is_empty() || cookie.chars().any(|c| matches!(c, '\n' | '\r' | '\0')) {
        return Err(ServiceError::InvalidArgs(
            "invalid polkit cookie".to_owned(),
        ));
    }
    Ok(cookie)
}

/// Validates that `username` is a safe Unix username and belongs to the prompt's eligible
/// `identities`.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `username` is malformed or not authorized for the prompt.
pub fn validate_polkit_username<'a>(
    username: &'a str,
    identities: &[PolkitIdentity],
) -> Result<&'a str, ServiceError> {
    if is_empty_or_flag(username) || username.chars().any(is_control_or_space) {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid polkit username: {username}"
        )));
    }
    if !identities.iter().any(|id| id.username == username) {
        return Err(ServiceError::InvalidArgs(format!(
            "username '{username}' is not in prompt identities"
        )));
    }
    Ok(username)
}

/// Looks up a Unix username for `uid` by scanning `/etc/passwd` (100% safe Rust, no libc FFI).
#[must_use]
pub fn lookup_username_by_uid(uid: u32) -> Option<String> {
    let contents = fs::read_to_string("/etc/passwd").ok()?;
    parse_username_from_passwd(&contents, uid)
}

/// Parses an `/etc/passwd`-formatted string to resolve `uid` -> username.
#[must_use]
pub fn parse_username_from_passwd(passwd: &str, uid: u32) -> Option<String> {
    for line in passwd.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut fields = trimmed.split(':');
        let (Some(name), Some(_pw), Some(uid_field)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if uid_field.parse::<u32>().ok() == Some(uid) && !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    None
}

/// Resolves PolicyKit1 `identities` tuples (`a(sa{sv})`) into structured [`PolkitIdentity`] entries.
#[must_use]
pub fn parse_polkit_identities(
    raw: &[(String, HashMap<String, OwnedValue>)],
) -> Vec<PolkitIdentity> {
    let mut out = Vec::new();
    for (kind, details) in raw {
        if kind == "unix-user" {
            let uid = details.get("uid").and_then(value_as_u32);
            let username = uid
                .and_then(lookup_username_by_uid)
                .or_else(|| uid.map(|u| u.to_string()))
                .unwrap_or_else(|| "root".to_owned());
            out.push(PolkitIdentity {
                kind: kind.clone(),
                uid,
                username,
            });
        }
    }
    out
}

fn value_as_u32(val: &OwnedValue) -> Option<u32> {
    if let Ok(v) = u32::try_from(val) {
        return Some(v);
    }
    if let Ok(v) = i32::try_from(val) {
        return u32::try_from(v).ok();
    }
    None
}

pub(super) fn select_default_identity(identities: &[PolkitIdentity]) -> String {
    if let Ok(current_user) = std::env::var("USER")
        && let Some(matched) = identities.iter().find(|id| id.username == current_user)
    {
        return matched.username.clone();
    }
    identities
        .first()
        .map(|id| id.username.clone())
        .unwrap_or_else(|| "root".to_owned())
}
