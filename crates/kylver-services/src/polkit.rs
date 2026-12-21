// SPDX-License-Identifier: MIT

//! Native PolicyKit1 Authentication Agent (`org.freedesktop.PolicyKit1.AuthenticationAgent`)
//! and LUKS encrypted drive unlock helper (`udisksctl` over stdin).
//!
//! This module is 100% safe Rust (`unsafe_code = "deny"`), verifies `uid == 0` callers via
//! `org.freedesktop.DBus.GetConnectionUnixUser` on both `BeginAuthentication` and
//! `CancelAuthentication`, discovers `polkit-agent-helper-1` across Linux distributions, pipes
//! credentials strictly over stdin, and overwrites all in-memory credential buffers with
//! [`zeroize::Zeroize`] immediately after writing.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;
use zbus::zvariant::OwnedValue;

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
/// Default systemd socket-activated helper endpoint introduced in polkit 127.
pub const DEFAULT_POLKIT_HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";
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
const LOGIND_USER_INTERFACE: &str = "org.freedesktop.login1.User";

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

/// Configurable helper binary and socket paths (overridable for deterministic offline unit tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolkitHelperConfig {
    /// Path to `polkit-agent-helper-1` (or a mock script in tests).
    pub polkit_helper_program: PathBuf,
    /// Optional systemd socket-activated helper endpoint (`/run/polkit/agent-helper.socket`).
    pub polkit_helper_socket: Option<PathBuf>,
    /// Program name or path for `udisksctl` (or a mock script in tests).
    pub udisksctl_program: PathBuf,
}

impl Default for PolkitHelperConfig {
    fn default() -> Self {
        let (polkit_helper_program, polkit_helper_socket) =
            validation::resolve_polkit_helper_defaults();
        Self {
            polkit_helper_program,
            polkit_helper_socket,
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        }
    }
}

mod validation;
use validation::select_default_identity;
pub use validation::{
    lookup_username_by_uid, parse_polkit_identities, parse_username_from_passwd,
    resolve_polkit_helper_path, resolve_polkit_helper_path_with, validate_block_device_path,
    validate_polkit_cookie, validate_polkit_username,
};

mod helpers;
pub use helpers::{HelperLine, SecretBytes, SubmitOutcome, parse_helper_line};
mod registration;
mod submission;

type Subscriber = Arc<dyn Fn(&PolkitSnapshot) + Send + Sync>;

struct PromptRequest {
    action_id: String,
    message: String,
    icon_name: String,
    details: BTreeMap<String, String>,
    cookie: String,
    identities: Vec<PolkitIdentity>,
}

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

    fn enqueue_polkit_prompt(
        &self,
        request: PromptRequest,
        reply_tx: Option<oneshot::Sender<Result<(), PolkitDbusError>>>,
    ) {
        let PromptRequest {
            action_id,
            message,
            icon_name,
            details,
            cookie,
            identities,
        } = request;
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
            PromptRequest {
                action_id,
                message,
                icon_name,
                details: ordered_details,
                cookie,
                identities: resolved,
            },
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

    /// Immediately cancels all active and queued authentication prompts without performing D-Bus I/O.
    pub fn cancel_all(&self) {
        if self.inner.cancel_all() {
            self.inner.notify();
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
            PromptRequest {
                action_id: action_id.into(),
                message: message.into(),
                icon_name: icon_name.into(),
                details,
                cookie: cookie.into(),
                identities,
            },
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
}

#[cfg(test)]
mod socket_tests;
#[cfg(test)]
mod tests;
