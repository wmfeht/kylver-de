// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};

use super::{ACCOUNTS_SERVICE_ICONS_DIR, is_valid_single_filename};

/// Resolves a sanitized username from candidate sources (`getpwuid_r`, `$USER`, `$LOGNAME`).
#[must_use]
pub fn resolve_username_with(
    pw_name: Option<String>,
    env_user: Option<String>,
    env_logname: Option<String>,
) -> Option<String> {
    [pw_name, env_user, env_logname]
        .into_iter()
        .find_map(|cand| {
            cand.and_then(|raw| {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.contains('\0') {
                    None
                } else {
                    Some(trimmed.to_owned())
                }
            })
        })
}

/// Extracts the full display name from a POSIX GECOS field (the substring before the first `,`).
#[must_use]
pub fn parse_gecos_display_name(gecos: &str) -> Option<String> {
    let full_name = gecos.split(',').next().unwrap_or_default().trim();
    if full_name.is_empty() || full_name.contains('\0') {
        None
    } else {
        Some(full_name.to_owned())
    }
}

/// Resolves the current effective user's login name via thread-safe `getpwuid_r(geteuid())`,
/// falling back to `$USER` and `$LOGNAME`.
#[must_use]
pub fn current_username() -> Option<String> {
    let pw_name = lookup_effective_passwd_entry().and_then(|entry| entry.username);
    let env_user = std::env::var("USER").ok();
    let env_logname = std::env::var("LOGNAME").ok();
    resolve_username_with(pw_name, env_user, env_logname)
}

/// Resolves the current effective user's display name from the POSIX `passwd` GECOS full-name
/// field (the text before the first `,`).
#[must_use]
pub fn current_display_name() -> Option<String> {
    lookup_effective_passwd_entry()
        .and_then(|entry| entry.gecos)
        .and_then(|gecos| parse_gecos_display_name(&gecos))
}

/// Discovers the user's avatar image path by checking `~/.face`, `~/.face.icon`, and
/// `/var/lib/AccountsService/icons/<username>` in priority order.
#[must_use]
pub fn discover_user_avatar(username: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| lookup_effective_passwd_entry().and_then(|entry| entry.home_dir));
    discover_user_avatar_in(
        home.as_deref(),
        Path::new(ACCOUNTS_SERVICE_ICONS_DIR),
        username,
    )
}

/// Deterministic helper for [`discover_user_avatar`] using explicit `home_dir` and
/// `accounts_icons_dir` paths.
///
/// Checks `<home_dir>/.face`, `<home_dir>/.face.icon`, and `<accounts_icons_dir>/<username>` in
/// order, rejecting invalid or path-traversal usernames before joining with `accounts_icons_dir`.
#[must_use]
pub fn discover_user_avatar_in(
    home_dir: Option<&Path>,
    accounts_icons_dir: &Path,
    username: &str,
) -> Option<PathBuf> {
    home_dir
        .and_then(|home| {
            [".face", ".face.icon"]
                .into_iter()
                .map(|name| home.join(name))
                .find(|path| path.is_file())
        })
        .or_else(|| {
            is_valid_single_filename(username)
                .then(|| accounts_icons_dir.join(username))
                .filter(|path| path.is_file())
        })
}

struct PasswdEntry {
    username: Option<String>,
    gecos: Option<String>,
    home_dir: Option<PathBuf>,
}

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX geteuid/getpwuid_r FFI is required to resolve the effective UID passwd entry safely"
)]
fn lookup_effective_passwd_entry() -> Option<PasswdEntry> {
    use std::mem::MaybeUninit;

    // SAFETY: `geteuid` is always safe to call and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let mut buf_size = 1024usize;
    let max_buf_size = 64 * 1024usize;

    loop {
        let mut pwd = MaybeUninit::<libc::passwd>::uninit();
        let mut buf = vec![0u8; buf_size];
        let mut result: *mut libc::passwd = std::ptr::null_mut();

        // SAFETY: `pwd` points to valid writable storage, `buf` has length `buf_size`, and
        // `result` receives either a pointer to `pwd` or null.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &raw mut result,
            )
        };

        if rc == libc::ERANGE && buf_size < max_buf_size {
            buf_size = buf_size.saturating_mul(2).min(max_buf_size);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }

        // SAFETY: `rc == 0` and `result` is non-null, so `getpwuid_r` initialized `pwd`.
        let pwd = unsafe { pwd.assume_init() };
        // SAFETY: the passwd fields remain valid while `buf` is live.
        return Some(unsafe { copy_passwd_entry(&pwd) });
    }
}

/// # Safety
/// Non-null string fields must remain valid NUL-terminated strings until the copy finishes.
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "copy passwd strings before releasing the lookup buffer"
)]
unsafe fn copy_passwd_entry(pwd: &libc::passwd) -> PasswdEntry {
    use std::ffi::{CStr, OsString};
    use std::os::unix::ffi::OsStringExt;

    let username = if pwd.pw_name.is_null() {
        None
    } else {
        // SAFETY: `pw_name` is a valid NUL-terminated C string stored inside `buf`.
        let cstr = unsafe { CStr::from_ptr(pwd.pw_name) };
        cstr.to_str().ok().map(str::to_owned)
    };

    let gecos = if pwd.pw_gecos.is_null() {
        None
    } else {
        // SAFETY: `pw_gecos` is a valid NUL-terminated C string stored inside `buf`.
        let cstr = unsafe { CStr::from_ptr(pwd.pw_gecos) };
        Some(cstr.to_string_lossy().into_owned())
    };

    let home_dir = if pwd.pw_dir.is_null() {
        None
    } else {
        // SAFETY: `pw_dir` is a valid NUL-terminated C string stored inside `buf`.
        let cstr = unsafe { CStr::from_ptr(pwd.pw_dir) };
        let bytes = cstr.to_bytes();
        if bytes.is_empty() {
            None
        } else {
            Some(PathBuf::from(OsString::from_vec(bytes.to_vec())))
        }
    };

    PasswdEntry {
        username,
        gecos,
        home_dir,
    }
}

#[cfg(not(unix))]
fn lookup_effective_passwd_entry() -> Option<PasswdEntry> {
    None
}
