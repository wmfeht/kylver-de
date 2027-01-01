// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;
use zbus::zvariant::OwnedValue;

use crate::ServiceError;

pub const POLKIT_BUS_NAME: &str = "org.freedesktop.PolicyKit1";
pub const POLKIT_AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
pub const POLKIT_AUTHORITY_INTERFACE: &str = "org.freedesktop.PolicyKit1.Authority";
pub const POLKIT_AGENT_PATH: &str = "/org/freedesktop/PolicyKit1/AuthenticationAgent";
pub const POLKIT_AGENT_INTERFACE: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";
pub const DEFAULT_POLKIT_HELPER_PATH: &str = "/usr/lib/polkit-1/polkit-agent-helper-1";
pub const DEFAULT_POLKIT_HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";
pub const DEFAULT_UDISKSCTL_PROGRAM: &str = "udisksctl";
pub const POLKIT_HELPER_ENV_VAR: &str = "KYLVER_POLKIT_HELPER";
pub const DRIVE_UNLOCK_ACTION_ID: &str = "org.kylver.drive-unlock";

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

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
pub enum PolkitDbusError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Cancelled(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PolkitPromptKind {
    Polkit,
    DriveUnlock { device: String, label: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitIdentity {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    pub username: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "message", rename_all = "kebab-case")]
pub enum PolkitPromptStatus {
    #[default]
    AwaitingInput,
    Authenticating,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitPrompt {
    pub cookie: String,
    pub kind: PolkitPromptKind,
    pub action_id: String,
    pub message: String,
    pub icon_name: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub details: BTreeMap<String, String>,
    pub identities: Vec<PolkitIdentity>,
    pub selected_identity: String,
    pub status: PolkitPromptStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_text: Option<String>,
    #[serde(default)]
    pub echo_on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default)]
    pub session_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<PolkitRequester>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitSnapshot {
    pub registered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<PolkitPrompt>,
    pub queue: Vec<PolkitPrompt>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolkitHelperConfig {
    pub polkit_helper_program: PathBuf,
    pub polkit_helper_socket: Option<PathBuf>,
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

mod attribution;
pub use attribution::{PolkitRequester, detect_pkexec_requester, detect_pkexec_requester_in};
mod expect;
pub use expect::{
    DEFAULT_EXPECT_TTL, ExpectationReceipt, ExpectationStore, PKEXEC_TRUNC_PREFIX_LEN,
    PKEXEC_TRUNC_SEP, PKEXEC_TRUNC_SUFFIX_LEN, PKEXEC_TRUNCATED_LEN, command_matches,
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
    attempt_id: u64,
    had_prompt: bool,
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
    proc_root: PathBuf,
    target_uid: u32,
    state: RwLock<PolkitState>,
    expectations: Mutex<ExpectationStore>,
    next_attempt_id: AtomicU64,
    active_sessions: Mutex<HashMap<String, submission::ActiveSession>>,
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
        self: &Arc<Self>,
        request: PromptRequest,
        requester: Option<PolkitRequester>,
        reply_tx: Option<oneshot::Sender<Result<(), PolkitDbusError>>>,
    ) -> Result<(), PolkitDbusError> {
        let PromptRequest {
            action_id,
            message,
            icon_name,
            details,
            cookie,
            identities,
        } = request;
        let selected_identity = select_default_identity(&identities);
        let program = details.get("program").cloned();
        let command_line = details.get("command_line").cloned();
        let mut prompt = PolkitPrompt {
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
            info_message: None,
            error_message: None,
            session_active: false,
            requester,
            expected_reason: None,
        };
        let is_front = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.prompts.iter().any(|p| p.prompt.cookie == prompt.cookie) {
                return Err(PolkitDbusError::Failed(format!(
                    "duplicate polkit cookie: {}",
                    prompt.cookie
                )));
            }
            // Lock order is strictly state -> expectations so duplicate cookies never consume an entry.
            prompt.expected_reason = self
                .expectations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take_matching(program.as_deref(), command_line.as_deref(), Instant::now());
            // Polkit prompts take priority ahead of queued DriveUnlock prompts.
            let insert_pos = st
                .prompts
                .iter()
                .position(|p| matches!(p.prompt.kind, PolkitPromptKind::DriveUnlock { .. }))
                .unwrap_or(st.prompts.len());
            st.prompts.insert(
                insert_pos,
                PromptEntry {
                    prompt,
                    attempt_id: 0,
                    had_prompt: false,
                    reply_tx,
                },
            );
            insert_pos == 0
        };
        if is_front {
            self.start_front_session_if_ready();
        }
        self.notify();
        Ok(())
    }

    fn cancel_prompt(self: &Arc<Self>, cookie: &str, reason: &str) -> bool {
        // Remove prompt from state FIRST so any racing submit() checking state after inserting
        // its session handle sees the prompt is gone and never spawns a helper.
        let (removed, was_front) = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = st.prompts.iter().position(|e| e.prompt.cookie == cookie) {
                (st.prompts.remove(pos), pos == 0)
            } else {
                (None, false)
            }
        };

        self.abort_session(cookie);

        if let Some(entry) = removed {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Err(PolkitDbusError::Cancelled(reason.to_owned())));
            }
            if was_front {
                self.start_front_session_if_ready();
            }
            self.notify();
            true
        } else {
            false
        }
    }

    fn complete_prompt_success(self: &Arc<Self>, cookie: &str, attempt_id: u64) -> bool {
        let (removed, was_front) = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = st
                .prompts
                .iter()
                .position(|e| e.prompt.cookie == cookie && e.attempt_id == attempt_id)
            {
                (st.prompts.remove(pos), pos == 0)
            } else {
                (None, false)
            }
        };

        if let Some(entry) = removed {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Ok(()));
            }
            if was_front {
                self.start_front_session_if_ready();
            }
            self.notify();
            true
        } else {
            false
        }
    }

    fn cancel_all(&self) -> bool {
        // Drain prompts from state FIRST so racing submit() calls never observe a live prompt
        // after active_sessions has been drained.
        let entries: Vec<PromptEntry> = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prompts.drain(..).collect()
        };

        let cancels: Vec<oneshot::Sender<()>> = self
            .active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .filter_map(|(_, mut session)| session.cancel_tx.take())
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

async fn verify_sender_is_polkit_authority(
    conn: &Connection,
    header: &zbus::message::Header<'_>,
) -> Result<(), PolkitDbusError> {
    let sender = header.sender().ok_or_else(|| {
        tracing::warn!(
            target: "kylver_services::polkit",
            "rejecting AuthenticationAgent call with missing D-Bus sender"
        );
        PolkitDbusError::Failed("missing D-Bus sender".to_owned())
    })?;
    let dbus = DBusProxy::new(conn).await.map_err(|e| {
        tracing::warn!(
            target: "kylver_services::polkit",
            sender = %sender,
            error = %e,
            "rejecting AuthenticationAgent call: DBusProxy failed"
        );
        PolkitDbusError::Failed(format!("DBusProxy failed: {e}"))
    })?;
    let polkit_name = BusName::from_static_str(POLKIT_BUS_NAME).map_err(|e| {
        tracing::warn!(
            target: "kylver_services::polkit",
            sender = %sender,
            error = %e,
            "rejecting AuthenticationAgent call: invalid polkit bus name"
        );
        PolkitDbusError::Failed(format!("invalid polkit bus name: {e}"))
    })?;
    let owner = dbus.get_name_owner(polkit_name).await.map_err(|e| {
        tracing::warn!(
            target: "kylver_services::polkit",
            sender = %sender,
            bus_name = POLKIT_BUS_NAME,
            error = %e,
            "rejecting AuthenticationAgent call: failed to resolve PolicyKit1 owner"
        );
        PolkitDbusError::Failed(format!("GetNameOwner failed: {e}"))
    })?;
    if owner.as_str() != sender.as_str() {
        tracing::warn!(
            target: "kylver_services::polkit",
            sender = %sender,
            expected_owner = %owner,
            "rejecting unauthorized AuthenticationAgent caller"
        );
        return Err(PolkitDbusError::Failed(format!(
            "unauthorized AuthenticationAgent caller {sender} (expected {POLKIT_BUS_NAME} owner {owner})"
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
        verify_sender_is_polkit_authority(conn, &header).await?;
        if validate_polkit_cookie(&cookie).is_err() {
            return Err(PolkitDbusError::Failed("invalid polkit cookie".to_owned()));
        }
        let resolved = parse_polkit_identities(&identities);
        let ordered_details: BTreeMap<String, String> = details.into_iter().collect();
        let proc_root = self.inner.proc_root.clone();
        let target_uid = self.inner.target_uid;
        let program = ordered_details.get("program").cloned();
        let command_line = ordered_details.get("command_line").cloned();
        let requester = if program.is_some() || command_line.is_some() {
            tokio::task::spawn_blocking(move || {
                detect_pkexec_requester_in(
                    &proc_root,
                    target_uid,
                    program.as_deref(),
                    command_line.as_deref(),
                )
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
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
            requester,
            Some(reply_tx),
        )?;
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
        verify_sender_is_polkit_authority(conn, &header).await?;
        self.inner
            .cancel_prompt(&cookie, "Cancelled by polkit authority");
        Ok(())
    }
}

pub struct PolkitAgent {
    inner: Arc<PolkitAgentInner>,
}

impl PolkitAgent {
    #[must_use]
    pub fn offline() -> Self {
        Self::offline_with_helpers(PolkitHelperConfig::default())
    }

    #[must_use]
    pub fn offline_with_helpers(helpers: PolkitHelperConfig) -> Self {
        Self::build(
            helpers,
            PathBuf::from("/proc"),
            rustix::process::getuid().as_raw(),
        )
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn offline_with_proc_root(proc_root: PathBuf, target_uid: u32) -> Self {
        Self::build(PolkitHelperConfig::default(), proc_root, target_uid)
    }

    fn build(helpers: PolkitHelperConfig, proc_root: PathBuf, target_uid: u32) -> Self {
        Self {
            inner: Arc::new(PolkitAgentInner {
                helpers,
                proc_root,
                target_uid,
                state: RwLock::new(PolkitState {
                    registered: false,
                    prompts: VecDeque::new(),
                }),
                expectations: Mutex::new(ExpectationStore::default()),
                next_attempt_id: AtomicU64::new(0),
                active_sessions: Mutex::new(HashMap::new()),
                subscribers: Mutex::new(Vec::new()),
                connection: Mutex::new(None),
                session_id: Mutex::new(None),
                rt_handle: Mutex::new(None),
            }),
        }
    }

    pub fn expect(
        &self,
        command: impl AsRef<str>,
        reason: impl AsRef<str>,
    ) -> Result<ExpectationReceipt, ServiceError> {
        self.inner
            .expectations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .register(command.as_ref(), reason.as_ref(), Instant::now())
    }

    pub fn attach_runtime(&self, rt: &tokio::runtime::Handle) {
        *self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rt.clone());
        self.inner.start_front_session_if_ready();
    }

    #[must_use]
    pub fn helper_config(&self) -> &PolkitHelperConfig {
        &self.inner.helpers
    }

    #[must_use]
    pub fn snapshot(&self) -> PolkitSnapshot {
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    pub fn subscribe(&self, callback: impl Fn(&PolkitSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    pub fn cancel_all(&self) {
        if self.inner.cancel_all() {
            self.inner.notify();
        }
    }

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
        let requester = detect_pkexec_requester_in(
            &self.inner.proc_root,
            self.inner.target_uid,
            details.get("program").map(String::as_str),
            details.get("command_line").map(String::as_str),
        );
        let (tx, rx) = oneshot::channel();
        if let Err(err) = self.inner.enqueue_polkit_prompt(
            PromptRequest {
                action_id: action_id.into(),
                message: message.into(),
                icon_name: icon_name.into(),
                details,
                cookie: cookie.into(),
                identities,
            },
            requester,
            Some(tx),
        ) {
            let (err_tx, err_rx) = oneshot::channel();
            let _ = err_tx.send(Err(err));
            return err_rx;
        }
        rx
    }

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
                        info_message: None,
                        error_message: None,
                        session_active: false,
                        requester: None,
                        expected_reason: None,
                    },
                    attempt_id: 0,
                    had_prompt: false,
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

    pub fn select_identity(&self, cookie: &str, username: &str) -> bool {
        let (found, displaced, is_front_polkit) = {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(pos) = st.prompts.iter().position(|e| e.prompt.cookie == cookie) else {
                return false;
            };
            let entry = &mut st.prompts[pos];
            if !entry
                .prompt
                .identities
                .iter()
                .any(|id| id.username == username)
            {
                return false;
            }
            if entry.prompt.selected_identity == username {
                (true, None, false)
            } else {
                entry.prompt.selected_identity = username.to_owned();
                entry.attempt_id = 0;
                entry.had_prompt = false;
                entry.prompt.prompt_text = None;
                entry.prompt.echo_on = false;
                entry.prompt.info_message = None;
                entry.prompt.error_message = None;
                entry.prompt.status = PolkitPromptStatus::AwaitingInput;
                entry.prompt.session_active = false;
                let is_front = pos == 0 && matches!(entry.prompt.kind, PolkitPromptKind::Polkit);
                let old = self.inner.take_active_session_locked(cookie);
                (true, Some(old), is_front)
            }
        };
        if let Some(old) = displaced {
            submission::cancel_session(old);
            if is_front_polkit {
                self.inner.start_front_session_if_ready();
            }
            self.inner.notify();
        }
        found
    }

    pub fn cancel(&self, cookie: &str) -> bool {
        self.inner
            .cancel_prompt(cookie, "Authentication cancelled by user")
    }
}

#[cfg(test)]
mod expect_attribution_tests;
#[cfg(test)]
mod socket_tests;
#[cfg(test)]
mod tests;
