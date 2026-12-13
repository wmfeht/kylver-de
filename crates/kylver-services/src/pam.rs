//! Native Linux-PAM authentication service and zeroizing [`SecretBuffer`] for
//! Kylver's built-in session locker.
//!
//! Resolves an explicit PAM service override when configured and present, falling back to
//! `"kylver-lock"` (`/etc/pam.d/kylver-lock`) and then `"login"` (`/etc/pam.d/login`).
//! Password buffers are stored in [`SecretBuffer`], which uses [`zeroize::Zeroize`] to overwrite
//! secret bytes on backspace, clear, manual reallocation, and [`Drop`] without requiring `unsafe`
//! code. Native Linux-PAM C FFI and POSIX `getpwuid_r` lookups are strictly quarantined with
//! single-operation `unsafe` blocks.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

/// Primary PAM service name shipped by Kylver for session unlock.
pub const DEFAULT_PAM_SERVICE: &str = "kylver-lock";

/// Fallback PAM service name used when `/etc/pam.d/kylver-lock` is absent.
pub const FALLBACK_PAM_SERVICE: &str = "login";

/// Default system directory holding PAM service policy files.
pub const DEFAULT_PAM_DIR: &str = "/etc/pam.d";

/// Default AccountsService system directory holding per-user avatar icons.
pub const ACCOUNTS_SERVICE_ICONS_DIR: &str = "/var/lib/AccountsService/icons";

/// Initial heap capacity pre-allocated for [`SecretBuffer`] so typical passwords avoid
/// reallocation altogether.
pub const INITIAL_SECRET_CAPACITY: usize = 64;

/// Bounded capacity of the response queue between [`PamAuthWorker`] and its caller.
const WORKER_RESPONSE_CHANNEL_BOUND: usize = 8;

/// Dedicated OS thread name used by [`PamAuthWorker`].
const PAM_WORKER_THREAD_NAME: &str = "kylver-pam-worker";

/// Overwrites every byte in `bytes` with `0` using [`zeroize::Zeroize`] (volatile stores with a
/// compiler barrier so dead-store elimination cannot elide secret erasure).
pub fn zeroize_bytes(bytes: &mut [u8]) {
    bytes.zeroize();
}

/// Password/secret byte buffer that automatically zeroizes its contents on `clear`, `pop_char`,
/// reallocation, and `Drop`, and never prints its contents or length in `Debug` output.
pub struct SecretBuffer {
    bytes: Vec<u8>,
}

impl Default for SecretBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretBuffer {
    /// Creates an empty [`SecretBuffer`] with pre-allocated capacity to avoid early reallocations.
    #[must_use]
    pub fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(INITIAL_SECRET_CAPACITY),
        }
    }

    /// Creates a [`SecretBuffer`] initialized from a UTF-8 string slice.
    #[must_use]
    pub fn from_str_secret(secret: &str) -> Self {
        Self::from_bytes(secret.as_bytes())
    }

    /// Creates a [`SecretBuffer`] initialized from raw bytes.
    #[must_use]
    pub fn from_bytes(secret: &[u8]) -> Self {
        let mut bytes = Vec::with_capacity(secret.len().max(INITIAL_SECRET_CAPACITY));
        bytes.extend_from_slice(secret);
        Self { bytes }
    }

    /// Appends a single UTF-8 character to the secret buffer.
    ///
    /// When growth is required, allocates a fresh `2x` backing buffer, copies the bytes, and
    /// zeroizes the old allocation before freeing it so plaintext never lingers in freed heap
    /// memory. The stack-encoded UTF-8 scratch array is also zeroized immediately.
    pub fn push_char(&mut self, ch: char) {
        let mut encoded = [0u8; 4];
        let slice = ch.encode_utf8(&mut encoded);
        let needed = slice.len();
        if self.bytes.len().saturating_add(needed) > self.bytes.capacity() {
            let new_cap = self
                .bytes
                .capacity()
                .saturating_mul(2)
                .max(self.bytes.len().saturating_add(needed))
                .max(INITIAL_SECRET_CAPACITY);
            let mut next = Vec::with_capacity(new_cap);
            next.extend_from_slice(&self.bytes);
            next.extend_from_slice(slice.as_bytes());
            self.bytes.zeroize();
            self.bytes = next;
        } else {
            self.bytes.extend_from_slice(slice.as_bytes());
        }
        encoded.zeroize();
    }

    /// Removes the last UTF-8 character from the secret buffer, zeroizing its bytes before
    /// shrinking the buffer length. Returns `true` if a character was removed.
    pub fn pop_char(&mut self) -> bool {
        if self.bytes.is_empty() {
            return false;
        }
        // Walk backwards over UTF-8 continuation bytes (`10xxxxxx`) to find the char boundary.
        let mut idx = self.bytes.len() - 1;
        while idx > 0 && (self.bytes[idx] & 0b1100_0000) == 0b1000_0000 {
            idx -= 1;
        }
        self.bytes[idx..].zeroize();
        self.bytes.truncate(idx);
        true
    }

    /// Zeroizes all stored secret bytes and resets the logical length to `0`.
    pub fn clear(&mut self) {
        self.bytes.zeroize();
        self.bytes.clear();
    }

    /// Moves the secret bytes out into a fresh [`SecretBuffer`], leaving `self` empty without
    /// duplicating the secret in heap memory.
    #[must_use]
    pub fn take_secret(&mut self) -> Self {
        Self {
            bytes: std::mem::take(&mut self.bytes),
        }
    }

    /// Returns `true` if the buffer contains no bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Returns the number of UTF-8 bytes stored.
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.bytes.len()
    }

    /// Returns the number of Unicode scalar values stored (used to display masked dots).
    #[must_use]
    pub fn char_count(&self) -> usize {
        std::str::from_utf8(&self.bytes).map_or_else(|_| self.bytes.len(), |s| s.chars().count())
    }

    /// Borrows the raw secret bytes for immediate authentication.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for SecretBuffer {
    fn drop(&mut self) {
        self.bytes.zeroize();
        self.bytes.clear();
    }
}

impl fmt::Debug for SecretBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBuffer([REDACTED])")
    }
}

/// Outcome of a PAM authentication attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PamAuthResult {
    /// Credentials and account checks succeeded.
    Authenticated,
    /// Credentials were rejected (wrong password, expired account, or permission denied).
    Denied {
        /// Human-readable denial reason returned by PAM or a default failure message.
        message: String,
    },
    /// Account is temporarily locked out (e.g. `pam_faillock` threshold reached).
    LockedOut {
        /// Human-readable lockout banner returned by PAM (such as `pam_faillock`).
        message: String,
    },
    /// PAM infrastructure or system error prevented authentication from completing.
    Error(String),
}

impl PamAuthResult {
    /// Returns `true` if authentication succeeded.
    #[must_use]
    pub const fn is_authenticated(&self) -> bool {
        matches!(self, Self::Authenticated)
    }

    /// Returns a human-readable status message for non-authenticated outcomes.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Authenticated => None,
            Self::Denied { message } | Self::LockedOut { message } | Self::Error(message) => {
                Some(message.as_str())
            }
        }
    }
}

/// Validates that `name` is a single safe filename component (no path separators, NUL bytes, or
/// `.` / `..` traversal).
fn is_valid_single_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && name != "."
        && name != ".."
}

/// Resolves the PAM service name to use on this host: prefers `override_name` when valid and
/// present in `/etc/pam.d`, then `"kylver-lock"`, and finally falls back to `"login"`.
#[must_use]
pub fn resolve_pam_service(override_name: Option<&str>) -> String {
    resolve_pam_service_in(Path::new(DEFAULT_PAM_DIR), override_name)
}

/// Resolves the PAM service name against an explicit PAM configuration directory (deterministic
/// for offline tests).
///
/// Prefers `override_name` if it is a valid single filename (rejecting `/`, `\`, `\0`, `.`, `..`)
/// and exists as a file in `pam_dir`, then [`DEFAULT_PAM_SERVICE`], then [`FALLBACK_PAM_SERVICE`].
#[must_use]
pub fn resolve_pam_service_in(pam_dir: &Path, override_name: Option<&str>) -> String {
    if let Some(raw) = override_name {
        let candidate = raw.trim();
        if is_pam_service_configured_in(pam_dir, candidate) {
            return candidate.to_owned();
        }
    }
    if is_pam_service_configured_in(pam_dir, DEFAULT_PAM_SERVICE) {
        DEFAULT_PAM_SERVICE.to_owned()
    } else {
        FALLBACK_PAM_SERVICE.to_owned()
    }
}

/// Returns `true` if `/etc/pam.d/<service>` exists as a regular file (or symlink to one).
#[must_use]
pub fn is_pam_service_configured(service: &str) -> bool {
    is_pam_service_configured_in(Path::new(DEFAULT_PAM_DIR), service)
}

/// Returns `true` if `<pam_dir>/<service>` exists as a regular file, rejecting empty names,
/// NUL bytes, path separators, `.`, and `..`.
#[must_use]
pub fn is_pam_service_configured_in(pam_dir: &Path, service: &str) -> bool {
    if !is_valid_single_filename(service) {
        return false;
    }
    pam_dir.join(service).is_file()
}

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
    if let Some(home) = home_dir {
        for filename in [".face", ".face.icon"] {
            let candidate = home.join(filename);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if is_valid_single_filename(username) {
        let candidate = accounts_icons_dir.join(username);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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
    use std::ffi::{CStr, OsString};
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStringExt;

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

        return Some(PasswdEntry {
            username,
            gecos,
            home_dir,
        });
    }
}

#[cfg(not(unix))]
fn lookup_effective_passwd_entry() -> Option<PasswdEntry> {
    None
}

/// Abstract PAM authentication backend allowing deterministic offline testing.
pub trait PamAuthenticator: Send + Sync {
    /// Authenticates `username` with `password` bytes.
    fn authenticate(&self, username: &str, password: &[u8]) -> PamAuthResult;

    /// Returns the configured PAM service name.
    fn service_name(&self) -> &str;

    /// Returns `true` when the underlying PAM configuration is available.
    fn is_configured(&self) -> bool {
        true
    }
}

/// Production Linux-PAM authenticator linking `-lpam`.
#[derive(Clone, Debug)]
pub struct SystemPamAuthenticator {
    service: String,
    pam_dir: PathBuf,
}

impl SystemPamAuthenticator {
    /// Creates an authenticator pinned to a specific PAM service name (e.g. `"kylver-lock"`).
    #[must_use]
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            pam_dir: PathBuf::from(DEFAULT_PAM_DIR),
        }
    }

    /// Creates an authenticator using `"kylver-lock"` if configured, falling back to `"login"`.
    #[must_use]
    pub fn with_default_service() -> Self {
        Self::with_pam_dir(Path::new(DEFAULT_PAM_DIR), None)
    }

    /// Creates an authenticator using `override_name` if valid and configured in `/etc/pam.d`,
    /// otherwise `"kylver-lock"`, falling back to `"login"`.
    #[must_use]
    pub fn with_service_override(override_name: Option<&str>) -> Self {
        Self::with_pam_dir(Path::new(DEFAULT_PAM_DIR), override_name)
    }

    /// Creates an authenticator resolving its service name inside `pam_dir`.
    #[must_use]
    pub fn with_pam_dir(pam_dir: &Path, override_name: Option<&str>) -> Self {
        Self {
            service: resolve_pam_service_in(pam_dir, override_name),
            pam_dir: pam_dir.to_path_buf(),
        }
    }
}

impl PamAuthenticator for SystemPamAuthenticator {
    fn authenticate(&self, username: &str, password: &[u8]) -> PamAuthResult {
        #[cfg(target_os = "linux")]
        {
            linux_pam::authenticate(&self.service, username, password)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (username, password);
            PamAuthResult::Error("PAM authentication is only supported on Linux".to_owned())
        }
    }

    fn service_name(&self) -> &str {
        &self.service
    }

    fn is_configured(&self) -> bool {
        is_pam_service_configured_in(&self.pam_dir, &self.service)
    }
}

/// Deterministic mock [`PamAuthenticator`] for offline unit tests across crates.
pub struct MockPamAuthenticator {
    service: String,
    configured: bool,
    state: Mutex<MockPamState>,
}

struct MockPamState {
    expected_password: SecretBuffer,
    max_failures_before_lockout: Option<u32>,
    consecutive_failures: u32,
    forced_result: Option<PamAuthResult>,
    calls: u32,
}

impl MockPamAuthenticator {
    /// Creates a mock authenticator that accepts `expected_password` and denies anything else.
    #[must_use]
    pub fn accepting(expected_password: &str) -> Self {
        Self {
            service: DEFAULT_PAM_SERVICE.to_owned(),
            configured: true,
            state: Mutex::new(MockPamState {
                expected_password: SecretBuffer::from_str_secret(expected_password),
                max_failures_before_lockout: None,
                consecutive_failures: 0,
                forced_result: None,
                calls: 0,
            }),
        }
    }

    /// Overrides the reported PAM service name.
    #[must_use]
    pub fn with_service_name(mut self, service: impl Into<String>) -> Self {
        self.service = service.into();
        self
    }

    /// Configures the mock to return [`PamAuthResult::LockedOut`] after `limit` consecutive
    /// failures.
    #[must_use]
    pub fn with_lockout_after(self, limit: u32) -> Self {
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.max_failures_before_lockout = Some(limit);
        }
        self
    }

    /// Configures whether [`PamAuthenticator::is_configured`] returns `true`.
    #[must_use]
    pub const fn with_configured(mut self, configured: bool) -> Self {
        self.configured = configured;
        self
    }

    /// Forces a fixed [`PamAuthResult`] for all subsequent calls.
    pub fn set_forced_result(&self, result: Option<PamAuthResult>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.forced_result = result;
    }

    /// Returns how many times [`PamAuthenticator::authenticate`] has been called.
    #[must_use]
    pub fn call_count(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .calls
    }
}

impl PamAuthenticator for MockPamAuthenticator {
    fn authenticate(&self, username: &str, password: &[u8]) -> PamAuthResult {
        if username.trim().is_empty() {
            return PamAuthResult::Error("username cannot be empty".to_owned());
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.calls = guard.calls.saturating_add(1);

        if let Some(forced) = &guard.forced_result {
            return forced.clone();
        }
        if let Some(limit) = guard.max_failures_before_lockout
            && guard.consecutive_failures >= limit
        {
            return PamAuthResult::LockedOut {
                message: format!("Account locked due to {limit} failed logins."),
            };
        }
        if password == guard.expected_password.as_bytes() {
            guard.consecutive_failures = 0;
            PamAuthResult::Authenticated
        } else {
            guard.consecutive_failures = guard.consecutive_failures.saturating_add(1);
            if let Some(limit) = guard.max_failures_before_lockout
                && guard.consecutive_failures >= limit
            {
                return PamAuthResult::LockedOut {
                    message: format!("Account locked due to {limit} failed logins."),
                };
            }
            PamAuthResult::Denied {
                message: "Authentication failed".to_owned(),
            }
        }
    }

    fn service_name(&self) -> &str {
        &self.service
    }

    fn is_configured(&self) -> bool {
        self.configured
    }
}

/// Authentication request dispatched to [`PamAuthWorker`].
#[derive(Debug)]
pub struct PamAuthRequest {
    /// Caller-assigned monotonic identifier echoed back in [`PamAuthResponse`].
    pub request_id: u64,
    /// Target login username.
    pub username: String,
    /// Zeroizing password buffer moved into the worker thread.
    pub password: SecretBuffer,
}

/// Authentication outcome returned by [`PamAuthWorker`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PamAuthResponse {
    /// Identifier matching the originating [`PamAuthRequest::request_id`].
    pub request_id: u64,
    /// Outcome returned by the configured [`PamAuthenticator`].
    pub result: PamAuthResult,
}

/// Error returned when [`PamAuthWorker::submit`] cannot accept a new request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PamWorkerSubmitError {
    /// Another authentication request is already executing on the worker thread.
    #[error("authentication request already in flight")]
    Busy,
    /// The worker thread has exited and can no longer process requests.
    #[error("PAM worker thread is disconnected")]
    Disconnected,
}

struct InFlightGuard {
    in_flight: Arc<AtomicBool>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.in_flight.store(false, Ordering::Release);
    }
}

/// Single dedicated OS-thread PAM worker that keeps blocking PAM / `pam_faildelay` calls off
/// the Wayland event loop and rejects concurrent in-flight submissions.
pub struct PamAuthWorker {
    authenticator: Arc<dyn PamAuthenticator>,
    req_tx: Option<mpsc::SyncSender<PamAuthRequest>>,
    resp_rx: Option<mpsc::Receiver<PamAuthResponse>>,
    in_flight: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl PamAuthWorker {
    /// Spawns a dedicated `"kylver-pam-worker"` OS thread backed by `authenticator`.
    ///
    /// # Errors
    ///
    /// Returns an [`std::io::Error`] if the OS thread cannot be spawned.
    pub fn spawn(authenticator: Arc<dyn PamAuthenticator>) -> std::io::Result<Self> {
        Self::spawn_with_waker(authenticator, || {})
    }

    /// Spawns a dedicated `"kylver-pam-worker"` OS thread backed by `authenticator`, invoking
    /// `on_ready` immediately after each [`PamAuthResponse`] is enqueued (for waking a `calloop`
    /// or `tokio` event loop without polling).
    ///
    /// # Errors
    ///
    /// Returns an [`std::io::Error`] if the OS thread cannot be spawned.
    pub fn spawn_with_waker(
        authenticator: Arc<dyn PamAuthenticator>,
        on_ready: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (req_tx, req_rx) = mpsc::sync_channel::<PamAuthRequest>(1);
        let (resp_tx, resp_rx) =
            mpsc::sync_channel::<PamAuthResponse>(WORKER_RESPONSE_CHANNEL_BOUND);
        let in_flight = Arc::new(AtomicBool::new(false));
        let worker_auth = Arc::clone(&authenticator);
        let worker_in_flight = Arc::clone(&in_flight);

        let join_handle = std::thread::Builder::new()
            .name(PAM_WORKER_THREAD_NAME.to_owned())
            .spawn(move || {
                while let Ok(mut req) = req_rx.recv() {
                    let guard = InFlightGuard {
                        in_flight: Arc::clone(&worker_in_flight),
                    };
                    let result = worker_auth.authenticate(&req.username, req.password.as_bytes());

                    // Immediately zeroize and drop the password inside the worker right after
                    // `authenticate()` returns.
                    req.password.clear();
                    drop(req.password);

                    // Release the in-flight gate *before* sending the response so a caller that
                    // wakes up on `resp_rx` and immediately submits a retry never sees a spurious
                    // `Busy` error.
                    drop(guard);

                    let send_ok = resp_tx
                        .send(PamAuthResponse {
                            request_id: req.request_id,
                            result,
                        })
                        .is_ok();
                    if !send_ok {
                        break;
                    }
                    on_ready();
                }
                worker_in_flight.store(false, Ordering::Release);
            })?;

        Ok(Self {
            authenticator,
            req_tx: Some(req_tx),
            resp_rx: Some(resp_rx),
            in_flight,
            join_handle: Some(join_handle),
        })
    }

    /// Submits a single `(request_id, username, password)` authentication attempt to the worker.
    ///
    /// Rejects concurrent in-flight requests with [`PamWorkerSubmitError::Busy`] so `pam_faildelay`
    /// cannot build a backlog, zeroizing `password` immediately on any error.
    ///
    /// # Errors
    ///
    /// Returns [`PamWorkerSubmitError::Busy`] if another authentication request is already in
    /// flight, or [`PamWorkerSubmitError::Disconnected`] if the worker thread has exited.
    pub fn submit(
        &self,
        request_id: u64,
        username: impl Into<String>,
        mut password: SecretBuffer,
    ) -> Result<(), PamWorkerSubmitError> {
        let Some(tx) = self.req_tx.as_ref() else {
            password.clear();
            return Err(PamWorkerSubmitError::Disconnected);
        };
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            password.clear();
            return Err(PamWorkerSubmitError::Busy);
        }

        let request = PamAuthRequest {
            request_id,
            username: username.into(),
            password,
        };
        match tx.try_send(request) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(mut rejected)) => {
                rejected.password.clear();
                self.in_flight.store(false, Ordering::Release);
                Err(PamWorkerSubmitError::Busy)
            }
            Err(mpsc::TrySendError::Disconnected(mut rejected)) => {
                rejected.password.clear();
                self.in_flight.store(false, Ordering::Release);
                Err(PamWorkerSubmitError::Disconnected)
            }
        }
    }

    /// Returns `true` while an authentication attempt is currently in flight.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Returns a reference to the underlying [`PamAuthenticator`].
    #[must_use]
    pub fn authenticator(&self) -> &Arc<dyn PamAuthenticator> {
        &self.authenticator
    }

    /// Non-blockingly polls for a completed [`PamAuthResponse`].
    ///
    /// # Errors
    ///
    /// Returns [`mpsc::TryRecvError::Empty`] if no response is ready yet, or
    /// [`mpsc::TryRecvError::Disconnected`] if the worker thread exited.
    pub fn try_recv(&self) -> Result<PamAuthResponse, mpsc::TryRecvError> {
        self.resp_rx
            .as_ref()
            .ok_or(mpsc::TryRecvError::Disconnected)?
            .try_recv()
    }

    /// Blocks until the next [`PamAuthResponse`] arrives or the worker thread exits.
    ///
    /// # Errors
    ///
    /// Returns [`mpsc::RecvError`] if the worker thread exited before sending a response.
    pub fn recv(&self) -> Result<PamAuthResponse, mpsc::RecvError> {
        self.resp_rx.as_ref().ok_or(mpsc::RecvError)?.recv()
    }

    /// Blocks up to `timeout` waiting for the next [`PamAuthResponse`].
    ///
    /// # Errors
    ///
    /// Returns [`mpsc::RecvTimeoutError::Timeout`] if `timeout` elapses, or
    /// [`mpsc::RecvTimeoutError::Disconnected`] if the worker thread exited.
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<PamAuthResponse, mpsc::RecvTimeoutError> {
        self.resp_rx
            .as_ref()
            .ok_or(mpsc::RecvTimeoutError::Disconnected)?
            .recv_timeout(timeout)
    }

    /// Closes both worker channels and waits for the worker thread to exit cleanly.
    pub fn shutdown(mut self) {
        self.req_tx.take();
        self.resp_rx.take();
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PamAuthWorker {
    fn drop(&mut self) {
        // Closing both `req_tx` and `resp_rx` unblocks the worker even if the bounded response
        // queue is full, allowing it to exit cleanly without blocking the caller.
        self.req_tx.take();
        self.resp_rx.take();
    }
}

// Linux-PAM return code constants (from `<security/_pam_types.h>`).
pub(crate) const PAM_SUCCESS: i32 = 0;
pub(crate) const PAM_PERM_DENIED: i32 = 6;
pub(crate) const PAM_AUTH_ERR: i32 = 7;
pub(crate) const PAM_CRED_INSUFFICIENT: i32 = 8;
pub(crate) const PAM_AUTHINFO_UNAVAIL: i32 = 9;
pub(crate) const PAM_USER_UNKNOWN: i32 = 10;
pub(crate) const PAM_MAXTRIES: i32 = 11;
pub(crate) const PAM_NEW_AUTHTOK_REQD: i32 = 12;
pub(crate) const PAM_ACCT_EXPIRED: i32 = 13;
pub(crate) const PAM_AUTHTOK_EXPIRED: i32 = 27;

/// Maps a Linux-PAM return status plus any `PAM_ERROR_MSG` / `PAM_TEXT_INFO` conversation messages
/// (such as `pam_faillock` lockout banners) into a [`PamAuthResult`].
#[must_use]
pub fn map_pam_status(
    status: i32,
    error_messages: &[String],
    info_messages: &[String],
    strerror: &str,
) -> PamAuthResult {
    if status == PAM_SUCCESS {
        return PamAuthResult::Authenticated;
    }

    let combined = combine_pam_messages(error_messages, info_messages);
    let looks_locked_out = status == PAM_MAXTRIES || is_lockout_message(&combined);

    if looks_locked_out {
        let message = if !combined.is_empty() {
            combined
        } else if !strerror.trim().is_empty() {
            strerror.trim().to_owned()
        } else {
            "Account temporarily locked due to too many failed attempts".to_owned()
        };
        return PamAuthResult::LockedOut { message };
    }

    match status {
        PAM_AUTH_ERR
        | PAM_PERM_DENIED
        | PAM_CRED_INSUFFICIENT
        | PAM_AUTHINFO_UNAVAIL
        | PAM_USER_UNKNOWN
        | PAM_ACCT_EXPIRED
        | PAM_AUTHTOK_EXPIRED
        | PAM_NEW_AUTHTOK_REQD => {
            let message = if !combined.is_empty() {
                combined
            } else if status == PAM_AUTH_ERR {
                "Authentication failed".to_owned()
            } else if !strerror.trim().is_empty() {
                strerror.trim().to_owned()
            } else {
                "Authentication denied".to_owned()
            };
            PamAuthResult::Denied { message }
        }
        _ => {
            let message = if !combined.is_empty() {
                combined
            } else if !strerror.trim().is_empty() {
                format!("PAM error ({status}): {}", strerror.trim())
            } else {
                format!("PAM error ({status})")
            };
            PamAuthResult::Error(message)
        }
    }
}

fn combine_pam_messages(error_messages: &[String], info_messages: &[String]) -> String {
    let mut parts = Vec::new();
    for msg in error_messages.iter().chain(info_messages.iter()) {
        let trimmed = msg.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing: &String| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
    }
    parts.join(" ")
}

fn is_lockout_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("account is locked")
        || lower.contains("account locked")
        || lower.contains("locked due to")
        || lower.contains("lockout")
        || lower.contains("too many failed")
        || lower.contains("left to unlock")
}

#[cfg(target_os = "linux")]
mod linux_pam {
    use std::cell::UnsafeCell;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::ptr;

    use super::{
        PAM_SUCCESS, PamAuthResult, SecretBuffer, is_valid_single_filename, map_pam_status,
        zeroize_bytes,
    };

    const PAM_BUF_ERR: c_int = 5;
    const PAM_CONV_ERR: c_int = 19;
    const PAM_PROMPT_ECHO_OFF: c_int = 1;
    const PAM_PROMPT_ECHO_ON: c_int = 2;
    const PAM_ERROR_MSG: c_int = 3;
    const PAM_TEXT_INFO: c_int = 4;
    const PAM_MAX_NUM_MSG: c_int = 32;

    #[repr(C)]
    struct PamHandle {
        _opaque: [u8; 0],
    }

    #[repr(C)]
    struct PamMessage {
        msg_style: c_int,
        msg: *const c_char,
    }

    #[repr(C)]
    struct PamResponse {
        resp: *mut c_char,
        resp_retcode: c_int,
    }

    type PamConvFn = unsafe extern "C" fn(
        num_msg: c_int,
        msg: *mut *const PamMessage,
        resp: *mut *mut PamResponse,
        appdata_ptr: *mut c_void,
    ) -> c_int;

    #[repr(C)]
    struct PamConv {
        conv: Option<PamConvFn>,
        appdata_ptr: *mut c_void,
    }

    #[expect(
        unsafe_code,
        reason = "linking libpam for native Linux session lock authentication"
    )]
    #[link(name = "pam")]
    unsafe extern "C" {
        fn pam_start(
            service_name: *const c_char,
            user: *const c_char,
            pam_conversation: *const PamConv,
            pamh: *mut *mut PamHandle,
        ) -> c_int;
        fn pam_authenticate(pamh: *mut PamHandle, flags: c_int) -> c_int;
        fn pam_acct_mgmt(pamh: *mut PamHandle, flags: c_int) -> c_int;
        fn pam_end(pamh: *mut PamHandle, pam_status: c_int) -> c_int;
        fn pam_strerror(pamh: *mut PamHandle, errnum: c_int) -> *const c_char;
    }

    struct ConvData {
        username: Vec<u8>,
        password: SecretBuffer,
        error_messages: Vec<String>,
        info_messages: Vec<String>,
    }

    impl Drop for ConvData {
        fn drop(&mut self) {
            self.password.clear();
        }
    }

    /// Zeroizes `ConvData::password` strictly through `UnsafeCell::get` while `PamHandle` is still
    /// live so `appdata_ptr` provenance stays valid for subsequent PAM calls (`pam_acct_mgmt`,
    /// `pam_end`).
    #[expect(
        unsafe_code,
        reason = "mutating UnsafeCell<ConvData> between synchronous libpam calls preserves appdata_ptr provenance"
    )]
    fn clear_conv_password(conv_data: &UnsafeCell<ConvData>) {
        // SAFETY: No PAM call is concurrently executing on this thread, and `conv_data.get()`
        // points to an initialized `ConvData` whose interior mutability is mediated by
        // `UnsafeCell`. The mutable reference ends before this helper returns.
        let data = unsafe { &mut *conv_data.get() };
        data.password.clear();
    }

    struct PamHandleGuard {
        handle: *mut PamHandle,
        last_status: c_int,
    }

    impl Drop for PamHandleGuard {
        #[expect(
            unsafe_code,
            reason = "pam_end releases the native libpam session handle"
        )]
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: `self.handle` was initialized by a successful `pam_start` call and is
                // ended exactly once here.
                let _ = unsafe { pam_end(self.handle, self.last_status) };
                self.handle = ptr::null_mut();
            }
        }
    }

    /// RAII guard for the `libc::calloc`-allocated `PamResponse` array inside `pam_conv_callback`.
    ///
    /// Zeroizes and frees any allocated response strings on both early error returns and panic
    /// unwinds unless explicitly disarmed via [`Self::into_raw`] right before handing ownership to
    /// Linux-PAM.
    struct RespArrayGuard {
        ptr: *mut PamResponse,
        count: usize,
    }

    impl RespArrayGuard {
        fn as_ptr(&self) -> *mut PamResponse {
            self.ptr
        }

        fn into_raw(mut self) -> *mut PamResponse {
            let raw = self.ptr;
            self.ptr = ptr::null_mut();
            self.count = 0;
            raw
        }
    }

    impl Drop for RespArrayGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                free_partial_responses(self.ptr, self.count);
                self.ptr = ptr::null_mut();
                self.count = 0;
            }
        }
    }

    /// Allocates a NUL-terminated C string via `libc::malloc` because Linux-PAM frees
    /// `pam_response.resp` with C `free()`.
    #[expect(
        unsafe_code,
        reason = "PAM contract requires response strings to be heap-allocated with C malloc/calloc"
    )]
    fn alloc_c_bytes(bytes: &[u8]) -> Option<*mut c_char> {
        let len = bytes.len();
        let alloc_len = len.checked_add(1)?;
        // SAFETY: `alloc_len` is non-zero (`len + 1`).
        let raw = unsafe { libc::malloc(alloc_len) }.cast::<u8>();
        if raw.is_null() {
            return None;
        }
        if len > 0 {
            // SAFETY: `bytes.as_ptr()` is valid for `len` bytes and `raw` is a fresh non-overlapping
            // allocation of size `len + 1`.
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), raw, len) };
        }
        // SAFETY: `raw.add(len)` is within the `len + 1` allocation.
        let nul_slot = unsafe { raw.add(len) };
        // SAFETY: `nul_slot` is a valid aligned writable pointer to the trailing NUL byte.
        unsafe { ptr::write(nul_slot, 0u8) };
        Some(raw.cast::<c_char>())
    }

    /// Zeroizes and frees any partially constructed `PamResponse` array on conversation failure.
    #[expect(
        unsafe_code,
        reason = "cleaning up C malloc/calloc buffers allocated inside pam_conv on error"
    )]
    fn free_partial_responses(responses: *mut PamResponse, count: usize) {
        if responses.is_null() {
            return;
        }
        for idx in 0..count {
            // SAFETY: `idx < count` is within the allocated `PamResponse` array.
            let slot = unsafe { responses.add(idx) };
            // SAFETY: `slot` points to an initialized `PamResponse` element.
            let resp_ptr = unsafe { (*slot).resp };
            if !resp_ptr.is_null() {
                // SAFETY: `resp_ptr` is a valid NUL-terminated C string allocated by `alloc_c_bytes`.
                let len = unsafe { libc::strlen(resp_ptr) };
                if len > 0 {
                    // SAFETY: `resp_ptr` is valid for `len` writable bytes.
                    let slice =
                        unsafe { std::slice::from_raw_parts_mut(resp_ptr.cast::<u8>(), len) };
                    zeroize_bytes(slice);
                }
                // SAFETY: `resp_ptr` was allocated by `libc::malloc`.
                unsafe { libc::free(resp_ptr.cast::<c_void>()) };
            }
        }
        // SAFETY: `responses` was allocated by `libc::calloc`.
        unsafe { libc::free(responses.cast::<c_void>()) };
    }

    #[expect(
        unsafe_code,
        reason = "Linux-PAM invokes an extern C conversation callback with raw pointers"
    )]
    unsafe extern "C" fn pam_conv_callback(
        num_msg: c_int,
        msg: *mut *const PamMessage,
        resp: *mut *mut PamResponse,
        appdata_ptr: *mut c_void,
    ) -> c_int {
        let outcome = std::panic::catch_unwind(|| {
            if resp.is_null() {
                return PAM_CONV_ERR;
            }
            // SAFETY: `resp` is a non-null out-pointer provided by libpam; initialize it to null
            // immediately so libpam never observes an uninitialized pointer on any error or unwind
            // path.
            unsafe {
                *resp = ptr::null_mut();
            }

            if num_msg <= 0 || num_msg > PAM_MAX_NUM_MSG || msg.is_null() || appdata_ptr.is_null() {
                return PAM_CONV_ERR;
            }

            let count = usize::try_from(num_msg).unwrap_or(0);
            if count == 0 {
                return PAM_CONV_ERR;
            }

            // SAFETY: `appdata_ptr` was derived from `UnsafeCell<ConvData>::get()` on the stack of
            // `authenticate`, outlives the PAM handle, and PAM invokes `conv` synchronously with
            // exclusive access on this thread.
            let conv_data = unsafe { &mut *appdata_ptr.cast::<ConvData>() };

            // SAFETY: `count > 0` and `size_of::<PamResponse>() > 0`.
            let raw_resp_array = unsafe { libc::calloc(count, std::mem::size_of::<PamResponse>()) }
                .cast::<PamResponse>();
            if raw_resp_array.is_null() {
                return PAM_BUF_ERR;
            }
            let resp_guard = RespArrayGuard {
                ptr: raw_resp_array,
                count,
            };

            for idx in 0..count {
                // SAFETY: `msg` points to an array of `count` `*const PamMessage` pointers.
                let msg_ptr_slot = unsafe { msg.add(idx) };
                // SAFETY: `msg_ptr_slot` is within the `count`-element array provided by libpam.
                let msg_ptr = unsafe { *msg_ptr_slot };
                if msg_ptr.is_null() {
                    return PAM_CONV_ERR;
                }
                // SAFETY: `msg_ptr` is non-null and valid per the Linux-PAM conversation contract.
                let pam_msg = unsafe { &*msg_ptr };
                // SAFETY: `idx < count` is within the `resp_guard` allocation.
                let resp_slot = unsafe { resp_guard.as_ptr().add(idx) };

                match pam_msg.msg_style {
                    PAM_PROMPT_ECHO_OFF => {
                        let Some(pw_c) = alloc_c_bytes(conv_data.password.as_bytes()) else {
                            return PAM_BUF_ERR;
                        };
                        // SAFETY: `resp_slot` points to a zero-initialized `PamResponse`.
                        unsafe {
                            (*resp_slot).resp = pw_c;
                        }
                    }
                    PAM_PROMPT_ECHO_ON => {
                        let Some(user_c) = alloc_c_bytes(&conv_data.username) else {
                            return PAM_BUF_ERR;
                        };
                        // SAFETY: `resp_slot` points to a zero-initialized `PamResponse`.
                        unsafe {
                            (*resp_slot).resp = user_c;
                        }
                    }
                    PAM_ERROR_MSG => {
                        if !pam_msg.msg.is_null() {
                            // SAFETY: `pam_msg.msg` is a NUL-terminated C string from PAM.
                            let text = unsafe { CStr::from_ptr(pam_msg.msg) }
                                .to_string_lossy()
                                .trim()
                                .to_owned();
                            if !text.is_empty() {
                                conv_data.error_messages.push(text);
                            }
                        }
                    }
                    PAM_TEXT_INFO => {
                        if !pam_msg.msg.is_null() {
                            // SAFETY: `pam_msg.msg` is a NUL-terminated C string from PAM.
                            let text = unsafe { CStr::from_ptr(pam_msg.msg) }
                                .to_string_lossy()
                                .trim()
                                .to_owned();
                            if !text.is_empty() {
                                conv_data.info_messages.push(text);
                            }
                        }
                    }
                    _ => {
                        return PAM_CONV_ERR;
                    }
                }
            }

            let finalized = resp_guard.into_raw();
            // SAFETY: `resp` is a non-null out-pointer provided by libpam.
            unsafe {
                *resp = finalized;
            }
            PAM_SUCCESS
        });

        outcome.unwrap_or(PAM_CONV_ERR)
    }

    #[expect(
        unsafe_code,
        reason = "pam_strerror returns a static/handle-owned C string describing a PAM error code"
    )]
    fn pam_error_string(handle: *mut PamHandle, status: c_int) -> String {
        // SAFETY: `pam_strerror` accepts either a valid `PamHandle` or null.
        let ptr = unsafe { pam_strerror(handle, status) };
        if ptr.is_null() {
            return String::new();
        }
        // SAFETY: `ptr` is non-null and NUL-terminated per libpam contract.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }

    #[expect(
        unsafe_code,
        reason = "invoking libpam pam_start, pam_authenticate, and pam_acct_mgmt"
    )]
    pub(super) fn authenticate(service: &str, username: &str, password: &[u8]) -> PamAuthResult {
        if !is_valid_single_filename(service) {
            return PamAuthResult::Error("invalid PAM service name".to_owned());
        }
        if username.is_empty() || username.contains('\0') {
            return PamAuthResult::Error("invalid username".to_owned());
        }
        if password.contains(&0u8) {
            return PamAuthResult::Denied {
                message: "Authentication failed".to_owned(),
            };
        }

        let Ok(c_service) = CString::new(service) else {
            return PamAuthResult::Error("invalid PAM service name".to_owned());
        };
        let Ok(c_username) = CString::new(username) else {
            return PamAuthResult::Error("invalid username".to_owned());
        };

        let conv_data = UnsafeCell::new(ConvData {
            username: username.as_bytes().to_vec(),
            password: SecretBuffer::from_bytes(password),
            error_messages: Vec::new(),
            info_messages: Vec::new(),
        });

        let conv = PamConv {
            conv: Some(pam_conv_callback),
            appdata_ptr: conv_data.get().cast::<c_void>(),
        };

        let mut raw_handle: *mut PamHandle = ptr::null_mut();
        // SAFETY: `c_service`, `c_username`, `conv`, and `raw_handle` are all valid pointers for
        // the duration of `pam_start`, and `conv_data` is declared before `guard` so it outlives
        // `pam_end`.
        let start_rc = unsafe {
            pam_start(
                c_service.as_ptr(),
                c_username.as_ptr(),
                &raw const conv,
                &raw mut raw_handle,
            )
        };

        if start_rc != PAM_SUCCESS {
            clear_conv_password(&conv_data);
            let err_str = pam_error_string(raw_handle, start_rc);
            if !raw_handle.is_null() {
                // SAFETY: `raw_handle` was populated by `pam_start` and must be ended before
                // consuming `conv_data`.
                let _ = unsafe { pam_end(raw_handle, start_rc) };
            }
            let conv_data = conv_data.into_inner();
            return map_pam_status(
                start_rc,
                &conv_data.error_messages,
                &conv_data.info_messages,
                &err_str,
            );
        }

        if raw_handle.is_null() {
            clear_conv_password(&conv_data);
            return PamAuthResult::Error("pam_start returned a null handle".to_owned());
        }

        let mut guard = PamHandleGuard {
            handle: raw_handle,
            last_status: start_rc,
        };

        // SAFETY: `guard.handle` is a valid active PAM handle and `conv_data` is pinned on stack
        // inside `UnsafeCell`.
        let auth_rc = unsafe { pam_authenticate(guard.handle, 0) };
        guard.last_status = auth_rc;

        // Immediately zeroize our copy of the password through `UnsafeCell::get()` as soon as
        // `pam_authenticate` returns, before running `pam_acct_mgmt` or `pam_end`.
        clear_conv_password(&conv_data);

        if auth_rc != PAM_SUCCESS {
            let err_str = pam_error_string(guard.handle, auth_rc);
            drop(guard);
            let conv_data = conv_data.into_inner();
            return map_pam_status(
                auth_rc,
                &conv_data.error_messages,
                &conv_data.info_messages,
                &err_str,
            );
        }

        // SAFETY: `guard.handle` is valid and `pam_authenticate` succeeded.
        let acct_rc = unsafe { pam_acct_mgmt(guard.handle, 0) };
        guard.last_status = acct_rc;

        let err_str = if acct_rc == PAM_SUCCESS {
            String::new()
        } else {
            pam_error_string(guard.handle, acct_rc)
        };
        drop(guard);
        let conv_data = conv_data.into_inner();
        map_pam_status(
            acct_rc,
            &conv_data.error_messages,
            &conv_data.info_messages,
            &err_str,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn zeroize_bytes_overwrites_entire_slice() {
        let mut buf = b"super-secret-password-123".to_vec();
        zeroize_bytes(&mut buf);
        assert!(buf.iter().all(|&b| b == 0));
    }

    #[test]
    fn secret_buffer_utf8_editing_redacted_debug_and_clear() {
        let mut secret = SecretBuffer::new();
        assert!(secret.is_empty());
        assert_eq!(secret.char_count(), 0);
        assert_eq!(format!("{secret:?}"), "SecretBuffer([REDACTED])");

        secret.push_char('p');
        secret.push_char('ä');
        secret.push_char('🔒');
        assert_eq!(secret.char_count(), 3);
        assert_eq!(secret.as_bytes(), "pä🔒".as_bytes());
        assert_eq!(format!("{secret:?}"), "SecretBuffer([REDACTED])");

        assert!(secret.pop_char());
        assert_eq!(secret.char_count(), 2);
        assert_eq!(secret.as_bytes(), "pä".as_bytes());

        assert!(secret.pop_char());
        assert_eq!(secret.as_bytes(), b"p");

        let taken = secret.take_secret();
        assert!(secret.is_empty());
        assert_eq!(taken.as_bytes(), b"p");
        assert_eq!(format!("{taken:?}"), "SecretBuffer([REDACTED])");

        let mut to_clear = SecretBuffer::from_str_secret("hunter2");
        to_clear.clear();
        assert!(to_clear.is_empty());
        assert_eq!(to_clear.len_bytes(), 0);
        assert!(!to_clear.pop_char());
    }

    #[test]
    fn secret_buffer_manual_reallocation_grows_beyond_initial_capacity() {
        let mut secret = SecretBuffer::new();
        let expected: String = (0..180)
            .map(|i| if i % 5 == 0 { 'é' } else { 'a' })
            .collect();
        for ch in expected.chars() {
            secret.push_char(ch);
        }
        assert_eq!(secret.char_count(), 180);
        assert_eq!(secret.as_bytes(), expected.as_bytes());
        assert!(secret.len_bytes() > INITIAL_SECRET_CAPACITY);
        assert_eq!(format!("{secret:?}"), "SecretBuffer([REDACTED])");

        secret.clear();
        assert!(secret.is_empty());
        assert_eq!(secret.len_bytes(), 0);
    }

    #[test]
    fn pam_service_resolution_prefers_override_then_kylver_lock_then_login_and_rejects_traversal() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Empty directory falls back to `login`.
        assert_eq!(
            resolve_pam_service_in(dir.path(), None),
            FALLBACK_PAM_SERVICE
        );
        assert_eq!(
            resolve_pam_service_in(dir.path(), Some("custom-lock")),
            FALLBACK_PAM_SERVICE
        );
        assert!(!is_pam_service_configured_in(
            dir.path(),
            DEFAULT_PAM_SERVICE
        ));

        // Adding `kylver-lock` selects it over `login`.
        std::fs::write(dir.path().join(DEFAULT_PAM_SERVICE), "#%PAM-1.0\n").expect("write pam");
        assert_eq!(
            resolve_pam_service_in(dir.path(), None),
            DEFAULT_PAM_SERVICE
        );
        assert!(is_pam_service_configured_in(
            dir.path(),
            DEFAULT_PAM_SERVICE
        ));

        // Missing override falls back to `kylver-lock`.
        assert_eq!(
            resolve_pam_service_in(dir.path(), Some("missing-service")),
            DEFAULT_PAM_SERVICE
        );

        // Present valid override wins over `kylver-lock`.
        std::fs::write(dir.path().join("custom-lock"), "#%PAM-1.0\n").expect("write custom pam");
        assert_eq!(
            resolve_pam_service_in(dir.path(), Some("custom-lock")),
            "custom-lock"
        );
        assert_eq!(
            resolve_pam_service_in(dir.path(), Some("  custom-lock  ")),
            "custom-lock"
        );

        // Path traversal, separators, NUL bytes, `.`, `..`, and empty names are strictly rejected.
        for bad in [
            "",
            ".",
            "..",
            "../passwd",
            "sub/service",
            "sub\\service",
            "bad\0name",
        ] {
            assert!(
                !is_pam_service_configured_in(dir.path(), bad),
                "expected `{bad:?}` to be rejected"
            );
            assert_eq!(
                resolve_pam_service_in(dir.path(), Some(bad)),
                DEFAULT_PAM_SERVICE,
                "expected invalid override `{bad:?}` to fall through to default"
            );
        }
    }

    #[test]
    fn username_and_display_name_resolution() {
        assert_eq!(
            resolve_username_with(
                Some("alice".to_owned()),
                Some("bob".to_owned()),
                Some("carol".to_owned()),
            ),
            Some("alice".to_owned())
        );
        assert_eq!(
            resolve_username_with(
                Some("   ".to_owned()),
                Some("bob".to_owned()),
                Some("carol".to_owned()),
            ),
            Some("bob".to_owned())
        );
        assert_eq!(
            resolve_username_with(None, Some("bad\0name".to_owned()), Some("carol".to_owned())),
            Some("carol".to_owned())
        );
        assert_eq!(resolve_username_with(None, None, None), None);
        assert!(current_username().is_some());

        assert_eq!(
            parse_gecos_display_name("Ada Lovelace,Room 42,555-0100,"),
            Some("Ada Lovelace".to_owned())
        );
        assert_eq!(
            parse_gecos_display_name("  Grace Hopper  "),
            Some("Grace Hopper".to_owned())
        );
        assert_eq!(parse_gecos_display_name(",,,"), None);
        assert_eq!(parse_gecos_display_name("   "), None);
        assert_eq!(parse_gecos_display_name("Bad\0Name,Office"), None);
    }

    #[test]
    fn discover_user_avatar_checks_home_then_accounts_service_and_rejects_traversal() {
        let root = tempfile::tempdir().expect("tempdir");
        let home = root.path().join("home");
        let accounts = root.path().join("accounts");
        std::fs::create_dir_all(&home).expect("mkdir home");
        std::fs::create_dir_all(&accounts).expect("mkdir accounts");

        assert_eq!(
            discover_user_avatar_in(Some(&home), &accounts, "alice"),
            None
        );

        // AccountsService icon is used when `~/.face` and `~/.face.icon` are absent.
        let accounts_icon = accounts.join("alice");
        std::fs::write(&accounts_icon, b"png").expect("write accounts icon");
        assert_eq!(
            discover_user_avatar_in(Some(&home), &accounts, "alice"),
            Some(accounts_icon.clone())
        );

        // Path traversal usernames must not resolve inside AccountsService icons directory.
        std::fs::write(root.path().join("secret"), b"nope").expect("write outside file");
        assert_eq!(
            discover_user_avatar_in(Some(&home), &accounts, "../secret"),
            None
        );
        assert_eq!(
            discover_user_avatar_in(Some(&home), &accounts, "bad/user"),
            None
        );
        assert_eq!(
            discover_user_avatar_in(Some(&home), &accounts, "bad\\user"),
            None
        );
        assert_eq!(
            discover_user_avatar_in(Some(&home), &accounts, "bad\0user"),
            None
        );
        assert_eq!(discover_user_avatar_in(Some(&home), &accounts, "."), None);
        assert_eq!(discover_user_avatar_in(Some(&home), &accounts, ".."), None);

        // `~/.face.icon` takes precedence over AccountsService icon.
        let face_icon = home.join(".face.icon");
        std::fs::write(&face_icon, b"png").expect("write .face.icon");
        assert_eq!(
            discover_user_avatar_in(Some(&home), &accounts, "alice"),
            Some(face_icon)
        );

        // `~/.face` takes highest precedence over `~/.face.icon` and AccountsService icon.
        let face = home.join(".face");
        std::fs::write(&face, b"png").expect("write .face");
        assert_eq!(
            discover_user_avatar_in(Some(&home), &accounts, "alice"),
            Some(face)
        );

        // Without a home directory, falls straight back to AccountsService.
        assert_eq!(
            discover_user_avatar_in(None, &accounts, "alice"),
            Some(accounts_icon)
        );
    }

    #[test]
    fn map_pam_status_handles_success_denied_faillock_maxtries_expired_and_errors() {
        assert_eq!(
            map_pam_status(PAM_SUCCESS, &[], &[], ""),
            PamAuthResult::Authenticated
        );
        assert!(PamAuthResult::Authenticated.is_authenticated());
        assert_eq!(PamAuthResult::Authenticated.message(), None);

        let denied = map_pam_status(PAM_AUTH_ERR, &[], &[], "Authentication failure");
        assert_eq!(
            denied,
            PamAuthResult::Denied {
                message: "Authentication failed".to_owned(),
            }
        );
        assert!(!denied.is_authenticated());
        assert_eq!(denied.message(), Some("Authentication failed"));

        // `pam_faillock` surfaces lockout messages via PAM_ERROR_MSG / PAM_TEXT_INFO with PAM_AUTH_ERR.
        assert_eq!(
            map_pam_status(
                PAM_AUTH_ERR,
                &["The account is locked due to 10 failed logins.".to_owned()],
                &["(2 minutes left to unlock)".to_owned()],
                "Authentication failure",
            ),
            PamAuthResult::LockedOut {
                message:
                    "The account is locked due to 10 failed logins. (2 minutes left to unlock)"
                        .to_owned(),
            }
        );

        assert_eq!(
            map_pam_status(PAM_MAXTRIES, &[], &[], "Maximum number of tries exceeded"),
            PamAuthResult::LockedOut {
                message: "Maximum number of tries exceeded".to_owned(),
            }
        );

        assert_eq!(
            map_pam_status(PAM_ACCT_EXPIRED, &[], &[], "User account has expired"),
            PamAuthResult::Denied {
                message: "User account has expired".to_owned(),
            }
        );

        assert_eq!(
            map_pam_status(4, &[], &[], "System error"),
            PamAuthResult::Error("PAM error (4): System error".to_owned())
        );
    }

    #[test]
    fn mock_pam_authenticator_tracks_attempts_and_lockout() {
        let auth = MockPamAuthenticator::accepting("correct-horse").with_lockout_after(2);
        assert_eq!(auth.service_name(), DEFAULT_PAM_SERVICE);
        assert!(auth.is_configured());

        assert!(matches!(
            auth.authenticate("alice", b"wrong1"),
            PamAuthResult::Denied { .. }
        ));
        assert!(matches!(
            auth.authenticate("alice", b"wrong2"),
            PamAuthResult::LockedOut { .. }
        ));
        // Even the right password stays locked out once limit is reached.
        assert!(matches!(
            auth.authenticate("alice", b"correct-horse"),
            PamAuthResult::LockedOut { .. }
        ));
        assert_eq!(auth.call_count(), 3);

        let fresh = MockPamAuthenticator::accepting("secret")
            .with_service_name("custom-lock")
            .with_configured(false);
        assert_eq!(fresh.service_name(), "custom-lock");
        assert!(!fresh.is_configured());
        assert_eq!(
            fresh.authenticate("alice", b"secret"),
            PamAuthResult::Authenticated
        );
    }

    #[test]
    fn pam_auth_worker_async_round_trip_and_waker() {
        let auth = Arc::new(MockPamAuthenticator::accepting("hunter2"));
        let wake_count = Arc::new(AtomicUsize::new(0));
        let wake_counter = Arc::clone(&wake_count);

        let worker = PamAuthWorker::spawn_with_waker(auth, move || {
            wake_counter.fetch_add(1, Ordering::Relaxed);
        })
        .expect("spawn worker");
        assert!(!worker.is_busy());

        worker
            .submit(1, "alice", SecretBuffer::from_str_secret("wrong"))
            .expect("submit denied request");
        let first = worker
            .recv_timeout(Duration::from_secs(2))
            .expect("receive first response");
        assert_eq!(first.request_id, 1);
        assert!(matches!(first.result, PamAuthResult::Denied { .. }));
        assert!(!worker.is_busy());

        worker
            .submit(2, "alice", SecretBuffer::from_str_secret("hunter2"))
            .expect("submit valid request");
        let second = worker
            .recv_timeout(Duration::from_secs(2))
            .expect("receive second response");
        assert_eq!(
            second,
            PamAuthResponse {
                request_id: 2,
                result: PamAuthResult::Authenticated,
            }
        );
        assert!(!worker.is_busy());
        assert_eq!(wake_count.load(Ordering::Relaxed), 2);

        worker.shutdown();
    }

    struct BlockingAuthenticator {
        started_tx: Mutex<Option<mpsc::Sender<()>>>,
        release_rx: Mutex<mpsc::Receiver<()>>,
    }

    impl PamAuthenticator for BlockingAuthenticator {
        fn authenticate(&self, _username: &str, password: &[u8]) -> PamAuthResult {
            if let Some(tx) = self
                .started_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = tx.send(());
            }
            let _ = self
                .release_rx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv_timeout(Duration::from_secs(5));
            if password == b"pass" {
                PamAuthResult::Authenticated
            } else {
                PamAuthResult::Denied {
                    message: "Authentication failed".to_owned(),
                }
            }
        }

        fn service_name(&self) -> &str {
            DEFAULT_PAM_SERVICE
        }
    }

    #[test]
    fn pam_auth_worker_rejects_concurrent_in_flight_requests() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let auth = Arc::new(BlockingAuthenticator {
            started_tx: Mutex::new(Some(started_tx)),
            release_rx: Mutex::new(release_rx),
        });

        let worker = PamAuthWorker::spawn(auth).expect("spawn blocking worker");
        worker
            .submit(10, "alice", SecretBuffer::from_str_secret("pass"))
            .expect("first submit accepted");

        // Wait until the worker thread is actively inside `authenticate()`.
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker entered authenticate");
        assert!(worker.is_busy());

        // Concurrent submission while `pam_faildelay`/auth is in flight must be rejected.
        let concurrent = worker.submit(11, "alice", SecretBuffer::from_str_secret("other"));
        assert_eq!(concurrent, Err(PamWorkerSubmitError::Busy));

        // Unblock the in-flight request and verify it completes cleanly.
        release_tx.send(()).expect("release worker");
        let resp = worker
            .recv_timeout(Duration::from_secs(2))
            .expect("receive unblocked response");
        assert_eq!(
            resp,
            PamAuthResponse {
                request_id: 10,
                result: PamAuthResult::Authenticated,
            }
        );
        assert!(!worker.is_busy());

        worker.shutdown();
    }

    #[test]
    fn pam_auth_worker_shutdown_does_not_deadlock_when_response_queue_is_full() {
        let auth = Arc::new(MockPamAuthenticator::accepting("pw"));
        let worker_auth = Arc::clone(&auth) as Arc<dyn PamAuthenticator>;
        let (woke_tx, woke_rx) = mpsc::channel();
        let worker = PamAuthWorker::spawn_with_waker(worker_auth, move || {
            let _ = woke_tx.send(());
        })
        .expect("spawn worker");

        // Fill all `WORKER_RESPONSE_CHANNEL_BOUND` (8) response slots without draining `resp_rx`.
        for idx in 1..=WORKER_RESPONSE_CHANNEL_BOUND {
            worker
                .submit(idx as u64, "alice", SecretBuffer::from_str_secret("pw"))
                .expect("submit to fill response queue");
            woke_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker produced response");
        }

        // Submit request #9: `authenticate()` runs and clears `in_flight`, then blocks on
        // `resp_tx.send(...)` because all 8 response slots are full.
        let ninth_id = (WORKER_RESPONSE_CHANNEL_BOUND + 1) as u64;
        worker
            .submit(ninth_id, "alice", SecretBuffer::from_str_secret("pw"))
            .expect("submit 9th request");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while (auth.call_count() as usize) < WORKER_RESPONSE_CHANNEL_BOUND + 1 || worker.is_busy() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for 9th request to block on full response channel"
            );
            std::thread::yield_now();
        }

        // Submit request #10 into the bounded request channel while the worker is blocked sending
        // response #9.
        let tenth_id = (WORKER_RESPONSE_CHANNEL_BOUND + 2) as u64;
        worker
            .submit(tenth_id, "alice", SecretBuffer::from_str_secret("pw"))
            .expect("submit 10th request");

        // `shutdown()` must drop `resp_rx` alongside `req_tx` so the worker unblocks and joins
        // promptly without deadlocking.
        let (done_tx, done_rx) = mpsc::channel();
        let shutdown_thread = std::thread::spawn(move || {
            worker.shutdown();
            let _ = done_tx.send(());
        });

        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker shutdown completed without deadlock");
        shutdown_thread.join().expect("shutdown thread joined");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn system_pam_authenticator_rejects_traversal_service_names_before_pam_start() {
        for bad in [
            "",
            ".",
            "..",
            "../passwd",
            "sub/service",
            "sub\\service",
            "bad\0name",
        ] {
            let auth = SystemPamAuthenticator::new(bad);
            assert_eq!(
                auth.authenticate("alice", b"secret"),
                PamAuthResult::Error("invalid PAM service name".to_owned()),
                "expected `{bad:?}` to be rejected before pam_start"
            );
        }
    }
}
