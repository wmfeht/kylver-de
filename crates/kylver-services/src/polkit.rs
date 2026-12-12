//! Native PolicyKit1 Authentication Agent (`org.freedesktop.PolicyKit1.AuthenticationAgent`)
//! and LUKS encrypted drive unlock helper (`udisksctl` over stdin).
//!
//! This module is 100% safe Rust (`unsafe_code = "deny"`), verifies `uid == 0` callers via
//! `org.freedesktop.DBus.GetConnectionUnixUser` on both `BeginAuthentication` and
//! `CancelAuthentication`, discovers `polkit-agent-helper-1` across Linux distributions, pipes
//! credentials strictly over stdin, and overwrites all in-memory credential buffers with
//! [`zeroize::Zeroize`] immediately after writing.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};
use zeroize::Zeroize;

use crate::ServiceError;

/// Well-known PolicyKit1 authority D-Bus service name on the system bus.
pub const POLKIT_BUS_NAME: &str = "org.freedesktop.PolicyKit1";
/// PolicyKit1 authority D-Bus object path.
pub const POLKIT_AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
/// PolicyKit1 authority D-Bus interface name.
pub const POLKIT_AUTHORITY_INTERFACE: &str = "org.freedesktop.PolicyKit1.Authority";
/// Object path exported by Kylver's native PolicyKit1 authentication agent.
pub const POLKIT_AGENT_PATH: &str = "/org/freedesktop/PolicyKit1/AuthenticationAgent";
/// D-Bus interface implemented by PolicyKit1 authentication agents.
pub const POLKIT_AGENT_INTERFACE: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";
/// Default fallback path for `polkit-agent-helper-1` when none of the candidate paths exist.
pub const DEFAULT_POLKIT_HELPER_PATH: &str = "/usr/lib/polkit-1/polkit-agent-helper-1";
/// Default `udisksctl` program name used for LUKS drive unlock prompts.
pub const DEFAULT_UDISKSCTL_PROGRAM: &str = "udisksctl";
/// Environment variable overriding `polkit-agent-helper-1` discovery with an explicit absolute path.
pub const POLKIT_HELPER_ENV_VAR: &str = "KYLVER_POLKIT_HELPER";
/// Synthetic action identifier attached to LUKS encrypted drive unlock prompts.
pub const DRIVE_UNLOCK_ACTION_ID: &str = "org.kylver.drive-unlock";

/// Multi-distro search paths for `polkit-agent-helper-1` in priority order.
pub const POLKIT_HELPER_CANDIDATE_PATHS: &[&str] = &[
    "/usr/lib/polkit-1/polkit-agent-helper-1",
    "/usr/libexec/polkit-agent-helper-1",
    "/usr/lib/x86_64-linux-gnu/polkit-1/polkit-agent-helper-1",
    "/usr/lib/aarch64-linux-gnu/polkit-1/polkit-agent-helper-1",
];

const LOGIND_BUS_NAME: &str = "org.freedesktop.login1";
const LOGIND_MANAGER_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";
const LOGIND_SESSION_INTERFACE: &str = "org.freedesktop.login1.Session";

/// D-Bus error returned from `BeginAuthentication` or `CancelAuthentication`.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
pub enum PolkitDbusError {
    /// Underlying `zbus` transport or wire error.
    #[zbus(error)]
    ZBus(zbus::Error),
    /// Authentication was cancelled by the user, authority, or agent shutdown.
    Cancelled(String),
    /// Authentication failed or caller authorization was rejected.
    Failed(String),
}

/// Distinguishes standard PolicyKit1 authorization prompts from LUKS drive unlock prompts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PolkitPromptKind {
    /// Standard `org.freedesktop.PolicyKit1.AuthenticationAgent` prompt.
    Polkit,
    /// Encrypted block device unlock prompt executed via `udisksctl unlock`.
    DriveUnlock {
        /// Validated `/dev/...` block device path.
        device: String,
        /// Human-readable drive label shown in the modal.
        label: String,
    },
}

/// Resolved Unix user identity eligible to authenticate a PolicyKit1 request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitIdentity {
    /// PolicyKit1 identity kind (typically `"unix-user"`).
    pub kind: String,
    /// Numeric Unix user ID, when supplied by PolicyKit1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    /// Resolved Unix login name.
    pub username: String,
}

/// Lifecycle state of an active [`PolkitPrompt`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "message", rename_all = "kebab-case")]
pub enum PolkitPromptStatus {
    /// Waiting for user credentials.
    #[default]
    AwaitingInput,
    /// Helper subprocess is verifying the submitted credentials.
    Authenticating,
    /// Most recent authentication attempt failed; prompt remains active for retry.
    Error(String),
}

/// Active or queued authentication prompt displayed to the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitPrompt {
    /// Unique PolicyKit1 authentication cookie (or synthetic `drive-unlock:<dev>` cookie).
    pub cookie: String,
    /// Whether this prompt is a PolicyKit1 request or a LUKS drive unlock request.
    pub kind: PolkitPromptKind,
    /// PolicyKit1 action identifier (e.g. `"org.freedesktop.policykit.exec"`).
    pub action_id: String,
    /// Localized prompt message supplied by the authority.
    pub message: String,
    /// Optional Freedesktop icon name for the action.
    pub icon_name: String,
    /// Technical and vendor metadata preserved from `BeginAuthentication`'s `details` map
    /// (`polkit.message`, `program`, `command_line`, vendor metadata, etc.).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub details: BTreeMap<String, String>,
    /// Eligible user identities allowed to authorize this prompt.
    pub identities: Vec<PolkitIdentity>,
    /// Currently selected identity username.
    pub selected_identity: String,
    /// Current authentication lifecycle status.
    pub status: PolkitPromptStatus,
    /// Optional PAM or passphrase input prompt label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_text: Option<String>,
    /// Whether typed input should be echoed (`true`) or masked (`false`).
    #[serde(default)]
    pub echo_on: bool,
}

/// Reactive snapshot of the PolicyKit1 agent registration status and pending prompt queue.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitSnapshot {
    /// Whether the agent is currently registered with `org.freedesktop.PolicyKit1.Authority`.
    pub registered: bool,
    /// Currently active prompt at the front of the queue, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<PolkitPrompt>,
    /// All pending prompts in display priority order (including `active`).
    pub queue: Vec<PolkitPrompt>,
}

/// Configurable helper binary paths (overridable for deterministic offline unit tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolkitHelperConfig {
    /// Path to `polkit-agent-helper-1` (or a mock script in tests).
    pub polkit_helper_program: PathBuf,
    /// Program name or path for `udisksctl` (or a mock script in tests).
    pub udisksctl_program: PathBuf,
}

impl Default for PolkitHelperConfig {
    fn default() -> Self {
        Self {
            polkit_helper_program: resolve_polkit_helper_path(),
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        }
    }
}

/// Validates an absolute helper executable path override, rejecting empty/whitespace-only values,
/// relative paths, NUL/control characters, empty segments (`//`), and `.` / `..` traversal
/// segments.
fn is_valid_helper_override(raw: &str) -> bool {
    if raw.trim().is_empty()
        || raw.chars().any(|c| c == '\0' || c.is_control())
        || !raw.starts_with('/')
    {
        return false;
    }
    let rel = &raw[1..];
    !rel.is_empty()
        && !rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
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

/// Parsed message emitted on stdout by `polkit-agent-helper-1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperLine {
    /// PAM prompt requesting masked user input (`PAM_PROMPT_ECHO_OFF`).
    PamPromptEchoOff(String),
    /// PAM prompt requesting visible user input (`PAM_PROMPT_ECHO_ON`).
    PamPromptEchoOn(String),
    /// PAM error message (`PAM_ERROR_MSG`).
    PamErrorMsg(String),
    /// Informational PAM message (`PAM_TEXT_INFO`).
    PamTextInfo(String),
    /// Authentication succeeded (`SUCCESS`).
    Success,
    /// Authentication failed (`FAILURE`).
    Failure,
    /// Unrecognized line emitted by the helper.
    Unknown(String),
}

/// Parses a single stdout line from `polkit-agent-helper-1`.
#[must_use]
pub fn parse_helper_line(line: &str) -> HelperLine {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed == "SUCCESS" {
        return HelperLine::Success;
    }
    if trimmed == "FAILURE" {
        return HelperLine::Failure;
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_PROMPT_ECHO_OFF") {
        return HelperLine::PamPromptEchoOff(rest.trim().to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_PROMPT_ECHO_ON") {
        return HelperLine::PamPromptEchoOn(rest.trim().to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_ERROR_MSG") {
        return HelperLine::PamErrorMsg(rest.trim().to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_TEXT_INFO") {
        return HelperLine::PamTextInfo(rest.trim().to_owned());
    }
    HelperLine::Unknown(trimmed.to_owned())
}

/// Outcome of a single authentication or drive-unlock attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// Credentials were accepted and the prompt has been completed.
    Succeeded,
    /// Credentials were rejected; the prompt remains active in error state for retry.
    Failed(String),
    /// The attempt was cancelled before completion.
    Cancelled,
}

/// Guarded byte buffer that overwrites its contents with zeroes on [`Self::zeroize_now`] or
/// [`Drop`], and always redacts its contents in [`fmt::Debug`].
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    /// Wraps raw secret bytes from `secret`, zeroizing the source [`String`] buffer.
    #[must_use]
    pub fn from_string(mut secret: String) -> Self {
        let bytes = std::mem::take(&mut secret).into_bytes();
        secret.zeroize();
        Self(bytes)
    }

    /// Wraps an owned byte vector for automatic zeroization on drop.
    #[must_use]
    fn from_vec(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Returns a read-only view of the secret bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Immediately overwrites every byte in the buffer with `0` and clears the length.
    pub fn zeroize_now(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBytes([REDACTED])")
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.0.zeroize();
    }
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

fn select_default_identity(identities: &[PolkitIdentity]) -> String {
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
    if device
        .chars()
        .any(|c| c == '\0' || c.is_control() || c.is_whitespace())
    {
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
    let rel = &device["/dev/".len()..];
    if rel.is_empty()
        || rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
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
    if username.is_empty()
        || username.starts_with('-')
        || username
            .chars()
            .any(|c| c == '\0' || c.is_control() || c.is_whitespace())
    {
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

type Subscriber = Arc<dyn Fn(&PolkitSnapshot) + Send + Sync>;

struct PromptEntry {
    prompt: PolkitPrompt,
    reply_tx: Option<oneshot::Sender<Result<(), PolkitDbusError>>>,
}

struct PolkitState {
    registered: bool,
    prompts: VecDeque<PromptEntry>,
}

impl PolkitState {
    fn snapshot(&self) -> PolkitSnapshot {
        let queue: Vec<PolkitPrompt> = self.prompts.iter().map(|e| e.prompt.clone()).collect();
        let active = queue.first().cloned();
        PolkitSnapshot {
            registered: self.registered,
            active,
            queue,
        }
    }
}

struct PolkitAgentInner {
    helpers: PolkitHelperConfig,
    state: RwLock<PolkitState>,
    next_attempt_id: AtomicU64,
    active_cancels: Mutex<HashMap<String, (u64, oneshot::Sender<()>)>>,
    subscribers: Mutex<Vec<Subscriber>>,
    connection: Mutex<Option<Connection>>,
    session_id: Mutex<Option<String>>,
    rt_handle: Mutex<Option<tokio::runtime::Handle>>,
}

impl PolkitAgentInner {
    fn notify(&self) {
        let snap = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot();
        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in listeners {
            cb(&snap);
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors PolicyKit1 BeginAuthentication parameters plus reply oneshot"
    )]
    fn enqueue_polkit_prompt(
        &self,
        action_id: String,
        message: String,
        icon_name: String,
        details: BTreeMap<String, String>,
        cookie: String,
        identities: Vec<PolkitIdentity>,
        reply_tx: Option<oneshot::Sender<Result<(), PolkitDbusError>>>,
    ) {
        let selected_identity = select_default_identity(&identities);
        let prompt = PolkitPrompt {
            cookie,
            kind: PolkitPromptKind::Polkit,
            action_id,
            message,
            icon_name,
            details,
            identities,
            selected_identity,
            status: PolkitPromptStatus::AwaitingInput,
            prompt_text: None,
            echo_on: false,
        };
        {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Polkit prompts take priority ahead of queued DriveUnlock prompts.
            let insert_pos = st
                .prompts
                .iter()
                .position(|p| matches!(p.prompt.kind, PolkitPromptKind::DriveUnlock { .. }))
                .unwrap_or(st.prompts.len());
            st.prompts
                .insert(insert_pos, PromptEntry { prompt, reply_tx });
        }
        self.notify();
    }

    fn cancel_prompt(&self, cookie: &str, reason: &str) -> bool {
        // Remove prompt from state FIRST so any racing submit() checking state after inserting
        // its cancel sender sees the prompt is gone and never spawns a subprocess.
        let removed = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = st.prompts.iter().position(|e| e.prompt.cookie == cookie) {
                st.prompts.remove(pos)
            } else {
                None
            }
        };

        if let Some((_, cancel_tx)) = self
            .active_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(cookie)
        {
            let _ = cancel_tx.send(());
        }

        if let Some(entry) = removed {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Err(PolkitDbusError::Cancelled(reason.to_owned())));
            }
            self.notify();
            true
        } else {
            false
        }
    }

    fn complete_prompt_success(&self, cookie: &str) {
        let _ = self
            .active_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(cookie);

        let removed = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = st.prompts.iter().position(|e| e.prompt.cookie == cookie) {
                st.prompts.remove(pos)
            } else {
                None
            }
        };

        if let Some(entry) = removed {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Ok(()));
            }
            self.notify();
        }
    }

    fn mark_prompt_status(&self, cookie: &str, status: PolkitPromptStatus) -> bool {
        let updated = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = st.prompts.iter_mut().find(|e| e.prompt.cookie == cookie) {
                entry.prompt.status = status;
                true
            } else {
                false
            }
        };
        if updated {
            self.notify();
        }
        updated
    }

    fn cancel_all(&self) -> bool {
        // Drain prompts from state FIRST so racing submit() calls never observe a live prompt
        // after active_cancels has been drained.
        let entries: Vec<PromptEntry> = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prompts.drain(..).collect()
        };

        let cancels: Vec<oneshot::Sender<()>> = self
            .active_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, (_, tx))| tx)
            .collect();
        for tx in cancels {
            let _ = tx.send(());
        }

        let had_entries = !entries.is_empty();
        for entry in entries {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Err(PolkitDbusError::Cancelled(
                    "Polkit agent shutting down".to_owned(),
                )));
            }
        }
        had_entries
    }
}

struct PolkitDbusInterface {
    inner: Arc<PolkitAgentInner>,
}

async fn verify_sender_is_root(
    conn: &Connection,
    header: &zbus::message::Header<'_>,
) -> Result<(), PolkitDbusError> {
    let sender = header
        .sender()
        .ok_or_else(|| PolkitDbusError::Failed("missing D-Bus sender".to_owned()))?;
    let dbus = DBusProxy::new(conn)
        .await
        .map_err(|e| PolkitDbusError::Failed(format!("DBusProxy failed: {e}")))?;
    let uid = dbus
        .get_connection_unix_user(BusName::from(sender.clone()))
        .await
        .map_err(|e| PolkitDbusError::Failed(format!("GetConnectionUnixUser failed: {e}")))?;
    if uid != 0 {
        return Err(PolkitDbusError::Failed(format!(
            "unauthorized AuthenticationAgent caller uid {uid} (expected uid 0)"
        )));
    }
    Ok(())
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl PolkitDbusInterface {
    #[expect(
        clippy::too_many_arguments,
        reason = "PolicyKit1 BeginAuthentication D-Bus signature plus zbus connection/header injectors"
    )]
    #[zbus(name = "BeginAuthentication")]
    async fn begin_authentication(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        action_id: String,
        message: String,
        icon_name: String,
        details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> Result<(), PolkitDbusError> {
        verify_sender_is_root(conn, &header).await?;
        if validate_polkit_cookie(&cookie).is_err() {
            return Err(PolkitDbusError::Failed("invalid polkit cookie".to_owned()));
        }
        let resolved = parse_polkit_identities(&identities);
        let ordered_details: BTreeMap<String, String> = details.into_iter().collect();
        let (reply_tx, reply_rx) = oneshot::channel();
        self.inner.enqueue_polkit_prompt(
            action_id,
            message,
            icon_name,
            ordered_details,
            cookie,
            resolved,
            Some(reply_tx),
        );
        match reply_rx.await {
            Ok(result) => result,
            Err(_) => Err(PolkitDbusError::Cancelled(
                "Authentication prompt dropped".to_owned(),
            )),
        }
    }

    #[zbus(name = "CancelAuthentication")]
    async fn cancel_authentication(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        cookie: String,
    ) -> Result<(), PolkitDbusError> {
        verify_sender_is_root(conn, &header).await?;
        self.inner
            .cancel_prompt(&cookie, "Cancelled by polkit authority");
        Ok(())
    }
}

/// Native PolicyKit1 Authentication Agent and encrypted drive-unlock coordinator.
pub struct PolkitAgent {
    inner: Arc<PolkitAgentInner>,
}

impl PolkitAgent {
    /// Creates an offline [`PolkitAgent`] without connecting to the system D-Bus (ideal for
    /// unit tests and headless execution).
    #[must_use]
    pub fn offline() -> Self {
        Self::offline_with_helpers(PolkitHelperConfig::default())
    }

    /// Creates an offline [`PolkitAgent`] with custom helper binary paths (for deterministic
    /// mock-script tests).
    #[must_use]
    pub fn offline_with_helpers(helpers: PolkitHelperConfig) -> Self {
        Self {
            inner: Arc::new(PolkitAgentInner {
                helpers,
                state: RwLock::new(PolkitState {
                    registered: false,
                    prompts: VecDeque::new(),
                }),
                next_attempt_id: AtomicU64::new(0),
                active_cancels: Mutex::new(HashMap::new()),
                subscribers: Mutex::new(Vec::new()),
                connection: Mutex::new(None),
                session_id: Mutex::new(None),
                rt_handle: Mutex::new(None),
            }),
        }
    }

    /// Returns the configured helper binary paths.
    #[must_use]
    pub fn helper_config(&self) -> &PolkitHelperConfig {
        &self.inner.helpers
    }

    /// Returns a cloned snapshot of registration status and queued prompts.
    #[must_use]
    pub fn snapshot(&self) -> PolkitSnapshot {
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    /// Registers a reactive listener notified whenever the prompt queue or status changes.
    pub fn subscribe(&self, callback: impl Fn(&PolkitSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    /// Connects to the system D-Bus, exports `org.freedesktop.PolicyKit1.AuthenticationAgent` at
    /// `/org/freedesktop/PolicyKit1/AuthenticationAgent`, and registers with
    /// `org.freedesktop.PolicyKit1.Authority` for the active logind session.
    ///
    /// Calling `register` when already registered is a no-op returning `Ok(())`.
    ///
    /// # Errors
    /// Returns [`ServiceError::Dbus`] if the system bus, session ID lookup, or authority
    /// registration fails.
    pub async fn register(&self, rt: &tokio::runtime::Handle) -> Result<(), ServiceError> {
        if self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .registered
        {
            return Ok(());
        }

        let conn = Connection::system()
            .await
            .map_err(|e| ServiceError::Dbus(format!("system bus unavailable: {e}")))?;

        let session_id = resolve_session_id(&conn).await?;
        let iface = PolkitDbusInterface {
            inner: Arc::clone(&self.inner),
        };
        conn.object_server()
            .at(POLKIT_AGENT_PATH, iface)
            .await
            .map_err(|e| ServiceError::Dbus(format!("failed to export polkit agent: {e}")))?;

        let authority = Proxy::new(
            &conn,
            POLKIT_BUS_NAME,
            POLKIT_AUTHORITY_PATH,
            POLKIT_AUTHORITY_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(format!("polkit authority proxy failed: {e}")))?;

        let locale = std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_default();
        let mut subject_details: HashMap<&str, Value<'_>> = HashMap::new();
        subject_details.insert("session-id", Value::from(session_id.as_str()));

        authority
            .call_method(
                "RegisterAuthenticationAgent",
                &(
                    ("unix-session", subject_details),
                    locale.as_str(),
                    POLKIT_AGENT_PATH,
                ),
            )
            .await
            .map_err(|e| ServiceError::Dbus(format!("RegisterAuthenticationAgent failed: {e}")))?;

        *self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn);
        *self
            .inner
            .session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session_id);
        *self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rt.clone());
        {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.registered = true;
        }
        self.inner.notify();
        Ok(())
    }

    /// Immediately cancels all active and queued authentication prompts without performing D-Bus I/O.
    pub fn cancel_all(&self) {
        if self.inner.cancel_all() {
            self.inner.notify();
        }
    }

    /// Unregisters the PolicyKit1 authentication agent cleanly from
    /// `org.freedesktop.PolicyKit1.Authority`.
    pub async fn unregister(&self) {
        let _ = self.inner.cancel_all();
        let conn = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let session_id = self
            .inner
            .session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();

        {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.registered = false;
        }
        self.inner.notify();

        if let (Some(conn), Some(session_id)) = (conn, session_id) {
            unregister_on_connection(&conn, &session_id).await;
        }
    }

    /// Enqueues a synthetic PolicyKit1 prompt directly (useful for deterministic offline testing).
    #[must_use]
    pub fn enqueue_test_prompt(
        &self,
        cookie: impl Into<String>,
        action_id: impl Into<String>,
        message: impl Into<String>,
        icon_name: impl Into<String>,
        identities: Vec<PolkitIdentity>,
    ) -> oneshot::Receiver<Result<(), PolkitDbusError>> {
        self.enqueue_test_prompt_with_details(
            cookie,
            action_id,
            message,
            icon_name,
            BTreeMap::new(),
            identities,
        )
    }

    /// Enqueues a synthetic PolicyKit1 prompt with explicit `details` metadata (useful for
    /// deterministic offline testing of vendor/technical detail disclosures).
    #[must_use]
    pub fn enqueue_test_prompt_with_details(
        &self,
        cookie: impl Into<String>,
        action_id: impl Into<String>,
        message: impl Into<String>,
        icon_name: impl Into<String>,
        details: BTreeMap<String, String>,
        identities: Vec<PolkitIdentity>,
    ) -> oneshot::Receiver<Result<(), PolkitDbusError>> {
        let (tx, rx) = oneshot::channel();
        self.inner.enqueue_polkit_prompt(
            action_id.into(),
            message.into(),
            icon_name.into(),
            details,
            cookie.into(),
            identities,
            Some(tx),
        );
        rx
    }

    /// Queues an encrypted drive unlock prompt returning its cookie. Duplicate requests for the
    /// same `device` reuse the existing cookie.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `device` fails strict `/dev/...` path validation.
    pub fn unlock_drive(
        &self,
        device: impl Into<String>,
        label: impl Into<String>,
    ) -> Result<String, ServiceError> {
        let device = device.into();
        let _ = validate_block_device_path(&device)?;
        let label = label.into();
        let cookie = format!("drive-unlock:{device}");
        let inserted = {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.prompts.iter().any(|e| e.prompt.cookie == cookie) {
                false
            } else {
                st.prompts.push_back(PromptEntry {
                    prompt: PolkitPrompt {
                        cookie: cookie.clone(),
                        kind: PolkitPromptKind::DriveUnlock {
                            device,
                            label: label.clone(),
                        },
                        action_id: DRIVE_UNLOCK_ACTION_ID.to_owned(),
                        message: format!("Unlock {label}"),
                        icon_name: "drive-harddisk-encrypted".to_owned(),
                        details: BTreeMap::new(),
                        identities: Vec::new(),
                        selected_identity: String::new(),
                        status: PolkitPromptStatus::AwaitingInput,
                        prompt_text: Some("Passphrase".to_owned()),
                        echo_on: false,
                    },
                    reply_tx: None,
                });
                true
            }
        };
        if inserted {
            self.inner.notify();
        }
        Ok(cookie)
    }

    /// Selects a different eligible user identity for the prompt identified by `cookie`.
    pub fn select_identity(&self, cookie: &str, username: &str) -> bool {
        let updated = {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = st.prompts.iter_mut().find(|e| e.prompt.cookie == cookie)
                && entry
                    .prompt
                    .identities
                    .iter()
                    .any(|id| id.username == username)
            {
                entry.prompt.selected_identity = username.to_owned();
                true
            } else {
                false
            }
        };
        if updated {
            self.inner.notify();
        }
        updated
    }

    /// Cancels an active or queued prompt, killing any in-flight helper process and replying
    /// cleanly to `BeginAuthentication`.
    pub fn cancel(&self, cookie: &str) -> bool {
        self.inner
            .cancel_prompt(cookie, "Authentication cancelled by user")
    }

    /// Submits credentials for `cookie`.
    ///
    /// - For Polkit prompts: spawns `polkit-agent-helper-1 <username>`, writes
    ///   `<cookie>\n<password>\n` to stdin, zeroizes password bytes immediately, and parses the
    ///   PAM line protocol (`PAM_PROMPT_ECHO_OFF` / `PAM_ERROR_MSG` / `SUCCESS` / `FAILURE`).
    ///   On `FAILURE`, keeps the prompt active in `Error(...)` state so the user can retry.
    /// - For `DriveUnlock` prompts: spawns
    ///   `udisksctl unlock --no-user-interaction --block-device=<device> --key-file /dev/stdin`,
    ///   writes passphrase ONLY on stdin (never argv), and zeroizes password bytes immediately.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `cookie` or `username` is invalid, `cookie` is unknown, or
    /// spawning/reading the helper fails.
    pub async fn submit(
        &self,
        cookie: &str,
        username: &str,
        password: String,
    ) -> Result<SubmitOutcome, ServiceError> {
        let mut secret = SecretBytes::from_string(password);

        if let Err(err) = validate_polkit_cookie(cookie) {
            secret.zeroize_now();
            return Err(err);
        }

        let prompt_info = {
            let st = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prompts
                .iter()
                .find(|e| e.prompt.cookie == cookie)
                .map(|e| {
                    (
                        e.prompt.kind.clone(),
                        e.prompt.selected_identity.clone(),
                        e.prompt.identities.clone(),
                    )
                })
        }
        .ok_or_else(|| {
            secret.zeroize_now();
            ServiceError::InvalidArgs(format!("unknown polkit prompt cookie: {cookie}"))
        })?;

        let (kind, fallback_user, identities) = prompt_info;
        let effective_user = if username.is_empty() {
            fallback_user
        } else {
            username.to_owned()
        };

        if matches!(kind, PolkitPromptKind::Polkit)
            && let Err(err) = validate_polkit_username(&effective_user, &identities)
        {
            secret.zeroize_now();
            return Err(err);
        }

        let attempt_id = self
            .inner
            .next_attempt_id
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (cancel_tx, cancel_rx) = oneshot::channel();
        {
            let mut map = self
                .inner
                .active_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, prev)) = map.insert(cookie.to_owned(), (attempt_id, cancel_tx)) {
                let _ = prev.send(());
            }
        }

        // Verify prompt is still queued AFTER inserting our cancel handle so a concurrent
        // cancel_prompt/cancel_all either removes our cancel handle or causes mark_prompt_status
        // to return false before we ever spawn a helper subprocess.
        if !self
            .inner
            .mark_prompt_status(cookie, PolkitPromptStatus::Authenticating)
        {
            {
                let mut map = self
                    .inner
                    .active_cancels
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if map.get(cookie).is_some_and(|(id, _)| *id == attempt_id) {
                    map.remove(cookie);
                }
            }
            secret.zeroize_now();
            return Ok(SubmitOutcome::Cancelled);
        }

        let outcome = match kind {
            PolkitPromptKind::Polkit => {
                run_polkit_helper(
                    &self.inner.helpers.polkit_helper_program,
                    cookie,
                    &effective_user,
                    secret,
                    cancel_rx,
                )
                .await
            }
            PolkitPromptKind::DriveUnlock { device, .. } => {
                run_udisks_unlock(
                    &self.inner.helpers.udisksctl_program,
                    &device,
                    secret,
                    cancel_rx,
                )
                .await
            }
        };

        // Only remove our own attempt's cancel sender so an earlier cancelled submit() cannot
        // strip a newer in-flight submit()'s cancel handle or overwrite its Authenticating state.
        let still_current = {
            let mut map = self
                .inner
                .active_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.get(cookie).is_some_and(|(id, _)| *id == attempt_id) {
                map.remove(cookie);
                true
            } else {
                false
            }
        };

        match outcome {
            Ok(SubmitOutcome::Succeeded) => {
                self.inner.complete_prompt_success(cookie);
                Ok(SubmitOutcome::Succeeded)
            }
            Ok(SubmitOutcome::Failed(msg)) => {
                if still_current {
                    self.inner
                        .mark_prompt_status(cookie, PolkitPromptStatus::Error(msg.clone()));
                }
                Ok(SubmitOutcome::Failed(msg))
            }
            Ok(SubmitOutcome::Cancelled) => Ok(SubmitOutcome::Cancelled),
            Err(err) => {
                if still_current {
                    self.inner
                        .mark_prompt_status(cookie, PolkitPromptStatus::Error(err.to_string()));
                }
                Err(err)
            }
        }
    }
}

impl Drop for PolkitAgent {
    fn drop(&mut self) {
        let _ = self.inner.cancel_all();
        let conn = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let session_id = self
            .inner
            .session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let rt = self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();

        if let (Some(conn), Some(session_id), Some(rt)) = (conn, session_id, rt) {
            rt.spawn(async move {
                unregister_on_connection(&conn, &session_id).await;
            });
        }
    }
}

async fn unregister_on_connection(conn: &Connection, session_id: &str) {
    if let Ok(authority) = Proxy::new(
        conn,
        POLKIT_BUS_NAME,
        POLKIT_AUTHORITY_PATH,
        POLKIT_AUTHORITY_INTERFACE,
    )
    .await
    {
        let mut subject_details: HashMap<&str, Value<'_>> = HashMap::new();
        subject_details.insert("session-id", Value::from(session_id));
        let _ = authority
            .call_method(
                "UnregisterAuthenticationAgent",
                &(("unix-session", subject_details), POLKIT_AGENT_PATH),
            )
            .await;
    }
    let _ = conn
        .object_server()
        .remove::<PolkitDbusInterface, _>(POLKIT_AGENT_PATH)
        .await;
}

async fn resolve_session_id(conn: &Connection) -> Result<String, ServiceError> {
    if let Ok(session_id) = std::env::var("XDG_SESSION_ID")
        && !session_id.trim().is_empty()
    {
        return Ok(session_id.trim().to_owned());
    }

    let manager = Proxy::new(
        conn,
        LOGIND_BUS_NAME,
        LOGIND_MANAGER_PATH,
        LOGIND_MANAGER_INTERFACE,
    )
    .await
    .map_err(|e| ServiceError::Dbus(format!("logind manager proxy failed: {e}")))?;

    let reply = manager
        .call_method("GetSessionByPID", &(std::process::id(),))
        .await
        .map_err(|e| ServiceError::Dbus(format!("logind GetSessionByPID failed: {e}")))?;
    let session_path: OwnedObjectPath = reply
        .body()
        .deserialize()
        .map_err(|e| ServiceError::Dbus(format!("invalid logind session path: {e}")))?;

    let session_proxy = Proxy::new(
        conn,
        LOGIND_BUS_NAME,
        session_path,
        LOGIND_SESSION_INTERFACE,
    )
    .await
    .map_err(|e| ServiceError::Dbus(format!("logind session proxy failed: {e}")))?;
    let id: String = session_proxy
        .get_property("Id")
        .await
        .map_err(|e| ServiceError::Dbus(format!("logind Session.Id lookup failed: {e}")))?;
    if id.trim().is_empty() {
        return Err(ServiceError::Dbus(
            "logind returned empty session id".to_owned(),
        ));
    }
    Ok(id)
}

async fn run_polkit_helper(
    program: &Path,
    cookie: &str,
    username: &str,
    mut secret: SecretBytes,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<SubmitOutcome, ServiceError> {
    let mut child = Command::new(program)
        .arg(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;

    let mut stdin = child.stdin.take();
    if let Some(ref mut s) = stdin {
        let mut cookie_line = Vec::with_capacity(cookie.len() + 1);
        cookie_line.extend_from_slice(cookie.as_bytes());
        cookie_line.push(b'\n');
        let write_res = s.write_all(&cookie_line).await;
        let flush_res = s.flush().await;
        if let Err(err) = write_res.and(flush_res) {
            tracing::debug!(error = %err, "polkit helper closed stdin after cookie");
            let _ = stdin.take();
        }
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ServiceError::Dbus("polkit helper missing stdout".to_owned()))?;
    let mut lines = BufReader::new(stdout).lines();

    let mut saw_success = false;
    let mut saw_failure = false;
    let mut last_error: Option<String> = None;

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                secret.zeroize_now();
                drop(stdin);
                let _ = child.kill().await;
                return Ok(SubmitOutcome::Cancelled);
            }
            next = lines.next_line() => {
                match next {
                    Ok(Some(line)) => {
                        match parse_helper_line(&line) {
                            HelperLine::PamPromptEchoOff(_) | HelperLine::PamPromptEchoOn(_) => {
                                if let Some(mut s) = stdin.take() {
                                    let mut raw_line = Vec::with_capacity(secret.as_bytes().len() + 1);
                                    raw_line.extend_from_slice(secret.as_bytes());
                                    raw_line.push(b'\n');
                                    secret.zeroize_now();
                                    let mut pw_line = SecretBytes::from_vec(raw_line);
                                    let write_res = s.write_all(pw_line.as_bytes()).await;
                                    pw_line.zeroize_now();
                                    let flush_res = s.flush().await;
                                    drop(s);
                                    if let Err(err) = write_res.and(flush_res) {
                                        tracing::debug!(error = %err, "polkit helper closed stdin during password write");
                                    }
                                }
                            }
                            HelperLine::Success => {
                                saw_success = true;
                                break;
                            }
                            HelperLine::Failure => {
                                saw_failure = true;
                                break;
                            }
                            HelperLine::PamErrorMsg(msg) if !msg.is_empty() => {
                                last_error = Some(msg);
                            }
                            HelperLine::PamTextInfo(_)
                            | HelperLine::PamErrorMsg(_)
                            | HelperLine::Unknown(_) => {}
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        secret.zeroize_now();
                        drop(stdin);
                        let _ = child.kill().await;
                        return Err(ServiceError::Io(err));
                    }
                }
            }
        }
    }

    secret.zeroize_now();
    drop(stdin);

    let status = tokio::select! {
        _ = &mut cancel_rx => {
            let _ = child.kill().await;
            return Ok(SubmitOutcome::Cancelled);
        }
        st = child.wait() => st?,
    };

    if saw_success && !saw_failure && status.success() {
        Ok(SubmitOutcome::Succeeded)
    } else {
        Ok(SubmitOutcome::Failed(
            last_error.unwrap_or_else(|| "Authentication failed".to_owned()),
        ))
    }
}

async fn run_udisks_unlock(
    program: &Path,
    device: &str,
    mut secret: SecretBytes,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<SubmitOutcome, ServiceError> {
    if let Err(err) = validate_block_device_path(device) {
        secret.zeroize_now();
        return Err(err);
    }

    let device_arg = format!("--block-device={device}");
    let mut child = Command::new(program)
        .args([
            "unlock",
            "--no-user-interaction",
            &device_arg,
            "--key-file",
            "/dev/stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        let write_res = stdin.write_all(secret.as_bytes()).await;
        secret.zeroize_now();
        let flush_res = stdin.flush().await;
        drop(stdin);
        if let Err(err) = write_res.and(flush_res) {
            tracing::debug!(error = %err, "udisksctl closed stdin early");
        }
    } else {
        secret.zeroize_now();
    }

    let mut stderr_pipe = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe.take() {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let status = tokio::select! {
        _ = &mut cancel_rx => {
            let _ = child.kill().await;
            stderr_task.abort();
            return Ok(SubmitOutcome::Cancelled);
        }
        st = child.wait() => st?,
    };

    let stderr_bytes = stderr_task.await.unwrap_or_default();
    if status.success() {
        Ok(SubmitOutcome::Succeeded)
    } else {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        let msg = if stderr.is_empty() {
            "Incorrect passphrase".to_owned()
        } else {
            stderr
        };
        Ok(SubmitOutcome::Failed(msg))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn write_executable_script(dir: &tempfile::TempDir, name: &str, body: &str) -> PathBuf {
        let path = dir.path().join(name);
        fs::write(&path, body).expect("write mock script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    #[test]
    fn parses_helper_line_protocol_and_passwd_entries() {
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_OFF Password: \n"),
            HelperLine::PamPromptEchoOff("Password:".to_owned())
        );
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_ON Verification code:"),
            HelperLine::PamPromptEchoOn("Verification code:".to_owned())
        );
        assert_eq!(
            parse_helper_line("PAM_ERROR_MSG Incorrect password"),
            HelperLine::PamErrorMsg("Incorrect password".to_owned())
        );
        assert_eq!(
            parse_helper_line("PAM_TEXT_INFO Touch sensor"),
            HelperLine::PamTextInfo("Touch sensor".to_owned())
        );
        assert_eq!(parse_helper_line("SUCCESS\n"), HelperLine::Success);
        assert_eq!(parse_helper_line("FAILURE\r\n"), HelperLine::Failure);
        assert_eq!(
            parse_helper_line("SOMETHING_ELSE\n"),
            HelperLine::Unknown("SOMETHING_ELSE".to_owned())
        );

        let passwd = "+\nmalformed_nis_entry\nroot:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:/bin/zsh\n";
        assert_eq!(
            parse_username_from_passwd(passwd, 1000).as_deref(),
            Some("alice")
        );
        assert_eq!(parse_username_from_passwd(passwd, 9999), None);
    }

    #[test]
    fn zeroizes_secret_bytes_buffer_and_redacts_debug() {
        let mut secret = SecretBytes::from_string("top-secret-passphrase".to_owned());
        assert_eq!(secret.as_bytes(), b"top-secret-passphrase");
        let dbg = format!("{secret:?}");
        assert!(!dbg.contains("top-secret-passphrase"));
        assert!(dbg.contains("REDACTED"));
        secret.zeroize_now();
        assert!(secret.as_bytes().is_empty());
    }

    #[test]
    fn resolves_multi_distro_helper_paths_and_validates_env_override() {
        let dir = tempfile::tempdir().expect("tempdir");
        let arch = dir.path().join("usr/lib/polkit-1/polkit-agent-helper-1");
        let fedora = dir.path().join("usr/libexec/polkit-agent-helper-1");
        let deb_x64 = dir
            .path()
            .join("usr/lib/x86_64-linux-gnu/polkit-1/polkit-agent-helper-1");
        let deb_arm = dir
            .path()
            .join("usr/lib/aarch64-linux-gnu/polkit-1/polkit-agent-helper-1");
        let candidates: Vec<&Path> = vec![&arch, &fedora, &deb_x64, &deb_arm];

        // When no candidate exists and no env override is set, fall back to default constant.
        assert_eq!(
            resolve_polkit_helper_path_with(None, &candidates),
            PathBuf::from(DEFAULT_POLKIT_HELPER_PATH)
        );

        // Create Debian aarch64 candidate first -> resolves to aarch64.
        fs::create_dir_all(deb_arm.parent().expect("parent")).expect("mkdir");
        fs::write(&deb_arm, "#!/bin/sh\n").expect("write");
        assert_eq!(resolve_polkit_helper_path_with(None, &candidates), deb_arm);

        // Create Debian x86_64 -> higher priority than aarch64.
        fs::create_dir_all(deb_x64.parent().expect("parent")).expect("mkdir");
        fs::write(&deb_x64, "#!/bin/sh\n").expect("write");
        assert_eq!(resolve_polkit_helper_path_with(None, &candidates), deb_x64);

        // Create Fedora /usr/libexec -> higher priority than Debian multiarch.
        fs::create_dir_all(fedora.parent().expect("parent")).expect("mkdir");
        fs::write(&fedora, "#!/bin/sh\n").expect("write");
        assert_eq!(resolve_polkit_helper_path_with(None, &candidates), fedora);

        // Create Arch /usr/lib/polkit-1 -> highest candidate priority.
        fs::create_dir_all(arch.parent().expect("parent")).expect("mkdir");
        fs::write(&arch, "#!/bin/sh\n").expect("write");
        assert_eq!(resolve_polkit_helper_path_with(None, &candidates), arch);

        // Valid absolute KYLVER_POLKIT_HELPER override beats all candidates.
        assert_eq!(
            resolve_polkit_helper_path_with(
                Some("/nix/store/abc/polkit-agent-helper-1"),
                &candidates
            ),
            PathBuf::from("/nix/store/abc/polkit-agent-helper-1")
        );

        // Invalid env overrides (empty, relative, traversal, dot/empty segments, control chars)
        // are ignored.
        for bad in [
            "",
            "   ",
            "relative/polkit-agent-helper-1",
            "/usr/lib/../bin/helper",
            "/usr/./bin/helper",
            "/usr//bin/helper",
            "/usr/bin/helper/",
            "/usr/lib/helper\n",
            "/usr/lib/helper\0",
            "/",
        ] {
            assert_eq!(
                resolve_polkit_helper_path_with(Some(bad), &candidates),
                arch,
                "expected invalid env override {bad:?} to be ignored"
            );
        }
    }

    #[test]
    fn handles_polkit_retry_success_details_priority_and_cancellation_offline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let helper = write_executable_script(
            &dir,
            "mock-polkit-helper.sh",
            r#"#!/bin/sh
IFS= read -r cookie
echo "PAM_PROMPT_ECHO_OFF Password:"
IFS= read -r password
if [ "$cookie" = "cookie-1" ] && [ "$password" = "correct-horse" ]; then
  echo "SUCCESS"
  exit 0
else
  echo "PAM_ERROR_MSG Wrong password"
  echo "FAILURE"
  exit 1
fi
"#,
        );

        let agent = PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: helper,
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        // Enqueue a DriveUnlock prompt first to verify Polkit prompts jump ahead in priority.
        let drive_cookie = agent
            .unlock_drive("/dev/nvme0n1p4", "Vault")
            .expect("drive unlock");

        let mut details = BTreeMap::new();
        details.insert("program".to_owned(), "/usr/bin/pacman".to_owned());
        details.insert("command_line".to_owned(), "/usr/bin/pacman -Syu".to_owned());

        let reply1 = agent.enqueue_test_prompt_with_details(
            "cookie-1",
            "org.freedesktop.policykit.exec",
            "Authentication is required to run /usr/bin/pacman",
            "security-high",
            details.clone(),
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        let reply2 = agent.enqueue_test_prompt(
            "cookie-2",
            "org.freedesktop.policykit.exec",
            "Second queued prompt",
            "security-high",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(0),
                username: "root".to_owned(),
            }],
        );

        let snap = agent.snapshot();
        assert_eq!(snap.queue.len(), 3);
        assert_eq!(snap.queue[0].cookie, "cookie-1");
        assert_eq!(snap.queue[0].details, details);
        assert_eq!(snap.queue[1].cookie, "cookie-2");
        assert_eq!(snap.queue[2].cookie, drive_cookie);
        assert_eq!(
            snap.active.as_ref().map(|p| p.cookie.as_str()),
            Some("cookie-1")
        );

        // Wrong password returns Failure and retains prompt in Error state for retry.
        let wrong = rt
            .block_on(agent.submit("cookie-1", "alice", "wrong-pass".to_owned()))
            .expect("submit wrong");
        assert_eq!(wrong, SubmitOutcome::Failed("Wrong password".to_owned()));
        assert_eq!(
            agent.snapshot().active.as_ref().map(|p| &p.status),
            Some(&PolkitPromptStatus::Error("Wrong password".to_owned()))
        );

        // Retry with correct password succeeds and resolves BeginAuthentication reply.
        let right = rt
            .block_on(agent.submit("cookie-1", "alice", "correct-horse".to_owned()))
            .expect("submit right");
        assert_eq!(right, SubmitOutcome::Succeeded);
        assert!(rt.block_on(reply1).expect("reply1 channel").is_ok());
        assert_eq!(agent.snapshot().queue.len(), 2);

        // Cancelling cookie-2 removes it and resolves BeginAuthentication with Cancelled error.
        assert!(agent.cancel("cookie-2"));
        let cancel_res = rt.block_on(reply2).expect("reply2 channel");
        assert!(matches!(cancel_res, Err(PolkitDbusError::Cancelled(_))));
        assert_eq!(agent.snapshot().queue.len(), 1);
        assert_eq!(
            agent.snapshot().active.as_ref().map(|p| p.cookie.as_str()),
            Some(drive_cookie.as_str())
        );
    }

    #[test]
    fn cancels_in_flight_helper_process_cleanly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let helper = write_executable_script(
            &dir,
            "slow-polkit-helper.sh",
            "#!/bin/sh\nIFS= read -r _cookie\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _pw\nexec sleep 30\n",
        );

        let agent = Arc::new(PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: helper,
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        }));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        let reply_rx = agent.enqueue_test_prompt(
            "slow-cookie",
            "org.freedesktop.policykit.exec",
            "Slow auth",
            "",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );

        let outcome = rt.block_on(async {
            let a1 = Arc::clone(&agent);
            let submit_fut =
                tokio::spawn(
                    async move { a1.submit("slow-cookie", "alice", "pw".to_owned()).await },
                );
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            assert!(agent.cancel("slow-cookie"));
            submit_fut.await.expect("join submit").expect("submit ok")
        });

        assert_eq!(outcome, SubmitOutcome::Cancelled);
        assert!(matches!(
            rt.block_on(reply_rx).expect("reply"),
            Err(PolkitDbusError::Cancelled(_))
        ));
    }

    #[test]
    fn unlock_drive_passes_passphrase_strictly_over_stdin_never_argv() {
        let dir = tempfile::tempdir().expect("tempdir");
        let argv_dump = dir.path().join("argv.txt");
        let stdin_dump = dir.path().join("stdin.txt");
        let mock_udisks = write_executable_script(
            &dir,
            "mock-udisksctl.sh",
            &format!(
                r#"#!/bin/sh
printf '%s\n' "$@" > '{}'
cat > '{}'
pw=$(cat '{}')
if [ "$pw" = "luks-secret-123" ]; then
  exit 0
else
  echo "Error unlocking: Incorrect passphrase" >&2
  exit 1
fi
"#,
                argv_dump.display(),
                stdin_dump.display(),
                stdin_dump.display()
            ),
        );

        let agent = PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: PathBuf::from(DEFAULT_POLKIT_HELPER_PATH),
            udisksctl_program: mock_udisks,
        });

        let cookie = agent
            .unlock_drive("/dev/nvme0n1p3", "Backup SSD · 1T")
            .expect("valid device");
        assert_eq!(
            agent
                .snapshot()
                .active
                .as_ref()
                .map(|p| p.action_id.as_str()),
            Some(DRIVE_UNLOCK_ACTION_ID)
        );
        // Duplicate queue for same device deduplicates cleanly.
        assert_eq!(
            agent
                .unlock_drive("/dev/nvme0n1p3", "Backup SSD · 1T")
                .expect("dedup device"),
            cookie
        );
        assert_eq!(agent.snapshot().queue.len(), 1);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        // Wrong passphrase -> stays queued with Error for retry.
        let fail = rt
            .block_on(agent.submit(&cookie, "", "bad-pass".to_owned()))
            .expect("submit bad");
        assert!(matches!(fail, SubmitOutcome::Failed(_)));
        assert_eq!(agent.snapshot().queue.len(), 1);

        // Correct passphrase -> succeeds and never appears in argv!
        let ok = rt
            .block_on(agent.submit(&cookie, "", "luks-secret-123".to_owned()))
            .expect("submit good");
        assert_eq!(ok, SubmitOutcome::Succeeded);
        assert!(agent.snapshot().queue.is_empty());

        let argv_text = fs::read_to_string(&argv_dump).expect("read argv");
        assert!(!argv_text.contains("luks-secret-123"));
        assert!(argv_text.contains("unlock"));
        assert!(argv_text.contains("--block-device=/dev/nvme0n1p3"));
        assert!(argv_text.contains("--key-file"));
        assert!(argv_text.contains("/dev/stdin"));

        let stdin_text = fs::read_to_string(&stdin_dump).expect("read stdin");
        assert_eq!(stdin_text, "luks-secret-123");
    }

    #[test]
    fn rejects_invalid_and_flag_like_block_device_paths() {
        let agent = PolkitAgent::offline();
        for bad in [
            "",
            "-b",
            "--read-only",
            "/tmp/fake-dev",
            "/dev/",
            "/dev/.",
            "/dev//",
            "/dev/./sda",
            "/dev/sda/",
            "/dev/../etc/passwd",
            "/dev/sda 1",
            "/dev/sda\n",
            "/dev/sda\0",
            "/dev/sda;rm",
        ] {
            assert!(
                validate_block_device_path(bad).is_err(),
                "expected validate_block_device_path to reject {bad:?}"
            );
            assert!(
                matches!(
                    agent.unlock_drive(bad, "Bad Drive"),
                    Err(ServiceError::InvalidArgs(_))
                ),
                "expected unlock_drive to reject {bad:?}"
            );
        }
        assert!(validate_block_device_path("/dev/mapper/luks-1").is_ok());
        assert!(validate_block_device_path("/dev/nvme0n1p3").is_ok());
    }

    #[test]
    fn cancel_all_notifies_subscribers_when_prompts_are_cleared() {
        use std::sync::atomic::AtomicUsize;

        let agent = PolkitAgent::offline();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        agent.subscribe(move |_| {
            hits_cb.fetch_add(1, Ordering::AcqRel);
        });

        // Empty cancel_all is a no-op and does not fire notifications.
        agent.cancel_all();
        assert_eq!(hits.load(Ordering::Acquire), 0);

        let mut rx = agent.enqueue_test_prompt(
            "cancel-all-cookie",
            "org.freedesktop.policykit.exec",
            "Authenticate",
            "security-high",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        assert_eq!(hits.load(Ordering::Acquire), 1);

        agent.cancel_all();
        assert_eq!(hits.load(Ordering::Acquire), 2);
        assert!(agent.snapshot().queue.is_empty());
        assert!(matches!(
            rx.try_recv().expect("cancel_all reply"),
            Err(PolkitDbusError::Cancelled(_))
        ));
    }

    #[test]
    fn validates_username_cookie_strict_success_and_attempt_tagged_cancels() {
        let dir = tempfile::tempdir().expect("tempdir");

        // 1. Helper that exits 0 WITHOUT printing SUCCESS MUST fail!
        let exit0_no_success = write_executable_script(
            &dir,
            "exit0-no-success.sh",
            "#!/bin/sh\nIFS= read -r _c\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _p\nexit 0\n",
        );
        let agent1 = PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: exit0_no_success,
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        });
        let _rx1 = agent1.enqueue_test_prompt(
            "c1",
            "org.freedesktop.policykit.exec",
            "Auth",
            "",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        // Malformed username / unauthorized user / newline cookie rejected with InvalidArgs.
        assert!(matches!(
            rt.block_on(agent1.submit("c1\ninjected", "alice", "pw".to_owned())),
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            rt.block_on(agent1.submit("c1", "root", "pw".to_owned())),
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            rt.block_on(agent1.submit("c1", "-alice", "pw".to_owned())),
            Err(ServiceError::InvalidArgs(_))
        ));

        let res1 = rt
            .block_on(agent1.submit("c1", "alice", "pw".to_owned()))
            .expect("submit");
        assert!(
            matches!(res1, SubmitOutcome::Failed(_)),
            "exit 0 without SUCCESS must NOT succeed"
        );

        // 2. Helper that prints SUCCESS but exits non-zero MUST fail!
        let success_exit1 = write_executable_script(
            &dir,
            "success-exit1.sh",
            "#!/bin/sh\nIFS= read -r _c\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _p\necho SUCCESS\nexit 1\n",
        );
        let agent2 = PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: success_exit1,
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        });
        let _rx2 = agent2.enqueue_test_prompt(
            "c2",
            "org.freedesktop.policykit.exec",
            "Auth",
            "",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        let res2 = rt
            .block_on(agent2.submit("c2", "alice", "pw".to_owned()))
            .expect("submit");
        assert!(
            matches!(res2, SubmitOutcome::Failed(_)),
            "SUCCESS with exit 1 must NOT succeed"
        );

        // 3. Overlapping submits: cancelled attempt 1 must NOT remove attempt 2's cancel handle!
        let slow_helper = write_executable_script(
            &dir,
            "slow-overlap.sh",
            "#!/bin/sh\nIFS= read -r _c\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _p\nexec sleep 30\n",
        );
        let agent3 = Arc::new(PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: slow_helper,
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        }));
        let _rx3 = agent3.enqueue_test_prompt(
            "c3",
            "org.freedesktop.policykit.exec",
            "Overlap",
            "",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );

        let (out1, out2) = rt.block_on(async {
            let a1 = Arc::clone(&agent3);
            let t1 = tokio::spawn(async move { a1.submit("c3", "alice", "pw1".to_owned()).await });
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let a2 = Arc::clone(&agent3);
            let t2 = tokio::spawn(async move { a2.submit("c3", "alice", "pw2".to_owned()).await });
            // Wait for attempt 1 to finish cancelling and attempt 2 to be running.
            let out1 = t1.await.expect("join t1").expect("t1 ok");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            // Now cancel("c3") MUST still cancel attempt 2 promptly!
            assert!(agent3.cancel("c3"));
            let out2 = t2.await.expect("join t2").expect("t2 ok");
            (out1, out2)
        });
        assert_eq!(out1, SubmitOutcome::Cancelled);
        assert_eq!(out2, SubmitOutcome::Cancelled);
    }
}
