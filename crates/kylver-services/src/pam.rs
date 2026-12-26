// SPDX-License-Identifier: MIT

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

pub const DEFAULT_PAM_SERVICE: &str = "kylver-lock";

pub const FALLBACK_PAM_SERVICE: &str = "login";

pub const DEFAULT_PAM_DIR: &str = "/etc/pam.d";

pub const ACCOUNTS_SERVICE_ICONS_DIR: &str = "/var/lib/AccountsService/icons";

pub const INITIAL_SECRET_CAPACITY: usize = 64;

const WORKER_RESPONSE_CHANNEL_BOUND: usize = 8;

const PAM_WORKER_THREAD_NAME: &str = "kylver-pam-worker";

pub fn zeroize_bytes(bytes: &mut [u8]) {
    bytes.zeroize();
}

pub struct SecretBuffer {
    bytes: Vec<u8>,
}

impl Default for SecretBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretBuffer {
    #[must_use]
    pub fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(INITIAL_SECRET_CAPACITY),
        }
    }

    #[must_use]
    pub fn from_str_secret(secret: &str) -> Self {
        Self::from_bytes(secret.as_bytes())
    }

    #[must_use]
    pub fn from_bytes(secret: &[u8]) -> Self {
        let mut bytes = Vec::with_capacity(secret.len().max(INITIAL_SECRET_CAPACITY));
        bytes.extend_from_slice(secret);
        Self { bytes }
    }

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

    pub fn clear(&mut self) {
        self.bytes.zeroize();
        self.bytes.clear();
    }

    #[must_use]
    pub fn take_secret(&mut self) -> Self {
        Self {
            bytes: std::mem::take(&mut self.bytes),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.bytes.len()
    }

    #[must_use]
    pub fn char_count(&self) -> usize {
        std::str::from_utf8(&self.bytes).map_or_else(|_| self.bytes.len(), |s| s.chars().count())
    }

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PamAuthResult {
    Authenticated,
    Denied { message: String },
    LockedOut { message: String },
    Error(String),
}

impl PamAuthResult {
    #[must_use]
    pub const fn is_authenticated(&self) -> bool {
        matches!(self, Self::Authenticated)
    }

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

fn is_valid_single_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && name != "."
        && name != ".."
}

#[must_use]
pub fn resolve_pam_service(override_name: Option<&str>) -> String {
    resolve_pam_service_in(Path::new(DEFAULT_PAM_DIR), override_name)
}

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

#[must_use]
pub fn is_pam_service_configured(service: &str) -> bool {
    is_pam_service_configured_in(Path::new(DEFAULT_PAM_DIR), service)
}

#[must_use]
pub fn is_pam_service_configured_in(pam_dir: &Path, service: &str) -> bool {
    if !is_valid_single_filename(service) {
        return false;
    }
    pam_dir.join(service).is_file()
}

mod identity;
pub use identity::{
    current_display_name, current_username, discover_user_avatar, discover_user_avatar_in,
    parse_gecos_display_name, resolve_username_with,
};

pub trait PamAuthenticator: Send + Sync {
    fn authenticate(&self, username: &str, password: &[u8]) -> PamAuthResult;

    fn service_name(&self) -> &str;

    fn is_configured(&self) -> bool {
        true
    }
}

#[derive(Clone, Debug)]
pub struct SystemPamAuthenticator {
    service: String,
    pam_dir: PathBuf,
}

impl SystemPamAuthenticator {
    #[must_use]
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            pam_dir: PathBuf::from(DEFAULT_PAM_DIR),
        }
    }

    #[must_use]
    pub fn with_default_service() -> Self {
        Self::with_pam_dir(Path::new(DEFAULT_PAM_DIR), None)
    }

    #[must_use]
    pub fn with_service_override(override_name: Option<&str>) -> Self {
        Self::with_pam_dir(Path::new(DEFAULT_PAM_DIR), override_name)
    }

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

    #[must_use]
    pub fn with_service_name(mut self, service: impl Into<String>) -> Self {
        self.service = service.into();
        self
    }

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

    #[must_use]
    pub const fn with_configured(mut self, configured: bool) -> Self {
        self.configured = configured;
        self
    }

    pub fn set_forced_result(&self, result: Option<PamAuthResult>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.forced_result = result;
    }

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

#[derive(Debug)]
pub struct PamAuthRequest {
    pub request_id: u64,
    pub username: String,
    pub password: SecretBuffer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PamAuthResponse {
    pub request_id: u64,
    pub result: PamAuthResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PamWorkerSubmitError {
    #[error("authentication request already in flight")]
    Busy,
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

pub struct PamAuthWorker {
    authenticator: Arc<dyn PamAuthenticator>,
    req_tx: Option<mpsc::SyncSender<PamAuthRequest>>,
    resp_rx: Option<mpsc::Receiver<PamAuthResponse>>,
    in_flight: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl PamAuthWorker {
    pub fn spawn(authenticator: Arc<dyn PamAuthenticator>) -> std::io::Result<Self> {
        Self::spawn_with_waker(authenticator, || {})
    }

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

    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.in_flight.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn authenticator(&self) -> &Arc<dyn PamAuthenticator> {
        &self.authenticator
    }

    pub fn try_recv(&self) -> Result<PamAuthResponse, mpsc::TryRecvError> {
        self.resp_rx
            .as_ref()
            .ok_or(mpsc::TryRecvError::Disconnected)?
            .try_recv()
    }

    pub fn recv(&self) -> Result<PamAuthResponse, mpsc::RecvError> {
        self.resp_rx.as_ref().ok_or(mpsc::RecvError)?.recv()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<PamAuthResponse, mpsc::RecvTimeoutError> {
        self.resp_rx
            .as_ref()
            .ok_or(mpsc::RecvTimeoutError::Disconnected)?
            .recv_timeout(timeout)
    }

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

mod status;
pub use status::*;

#[cfg(target_os = "linux")]
mod linux_pam;

#[cfg(test)]
mod tests;
