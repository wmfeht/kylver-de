// SPDX-License-Identifier: MIT

use std::future::poll_fn;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::broker::live::{
    normalize_isolation, validate_capabilities, validate_duration_s,
};
use rustix::event::PollFlags;
use tokio::runtime::Runtime;
use tokio::time::{sleep, timeout, timeout_at};
use zbus::{
    Address, Connection, address::Transport, connection::Builder, export::futures_core::Stream,
    fdo::DBusProxy, zvariant::Fd,
};

use super::{NAME, PROMPT_LIMIT, Peer, Shell, owner, quiet};

const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const REVOKE_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveAudioInfo {
    pub muted: bool,
    pub volume_pct: u32,
    pub device_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveMuteOutcome {
    pub changed: bool,
    pub volume_pct: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveConsentError {
    Denied,
    Revoked,
    StaleTarget,
    InvalidArgument,
    Unavailable,
}

impl LiveConsentError {
    fn from_code(code: &str) -> Self {
        match code {
            "revoked" => Self::Revoked,
            "denied" => Self::Denied,
            "stale_target" => Self::StaleTarget,
            "invalid_argument" => Self::InvalidArgument,
            _ => Self::Unavailable,
        }
    }
}

pub struct LiveGrantRequest<'a> {
    pub client: &'a UnixStream,
    pub isolation: &'a str,
    pub capabilities: &'a [String],
    pub duration_s: u64,
    pub deadline: Instant,
}

pub struct LiveShell {
    runtime: Runtime,
    connection: Connection,
    shell: Shell,
    ticket: String,
    deadline: Instant,
    revoked: bool,
}

impl Drop for LiveShell {
    fn drop(&mut self) {
        self.revoke();
    }
}

impl LiveShell {
    pub fn request(req: LiveGrantRequest<'_>) -> Option<Self> {
        let broker = std::env::current_exe().ok()?;
        let address = Address::session().ok()?;
        let expected = broker.with_file_name("kylver-shell");
        Self::request_with(address, &expected, req)
    }

    pub fn request_with(
        address: Address,
        expected: &Path,
        req: LiveGrantRequest<'_>,
    ) -> Option<Self> {
        let isolation = normalize_isolation(req.isolation).ok()?;
        validate_capabilities(req.capabilities).ok()?;
        let duration_s = validate_duration_s(req.duration_s).ok()?;
        if !matches!(address.transport(), Transport::Unix(_)) {
            return None;
        }
        let client = Peer::client(req.client)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let prompt_deadline = req.deadline.min(Instant::now() + PROMPT_LIMIT);
        let target = PromptTarget {
            address,
            expected,
            client,
            socket: req.client,
            isolation,
            capabilities: req.capabilities,
            duration_s,
            deadline: prompt_deadline,
        };
        let outcome = runtime.block_on(prompt_live_session(target))?;
        let (connection, shell, ticket) = outcome;
        let now = Instant::now();
        let deadline = req.deadline.min(now + Duration::from_secs(duration_s));
        let mut live = Self {
            runtime,
            connection,
            shell,
            ticket,
            deadline,
            revoked: false,
        };
        if now >= deadline || !live.verify_owner() {
            live.revoke();
            return None;
        }
        Some(live)
    }

    pub fn ticket(&self) -> &str {
        &self.ticket
    }

    pub const fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn is_current(&self) -> bool {
        !self.revoked && Instant::now() < self.deadline && self.shell.peer.current()
    }

    pub fn inspect_default_audio(&mut self) -> Result<LiveAudioInfo, LiveConsentError> {
        if !self.verify_owner() {
            self.revoked = true;
            return Err(LiveConsentError::Revoked);
        }
        let reply = self
            .call_with_timeout(
                "InspectDefaultAudio",
                &(self.ticket.as_str(),),
                CALL_TIMEOUT,
            )
            .ok_or(LiveConsentError::Unavailable)?;
        if !self.verify_owner() {
            self.revoked = true;
            return Err(LiveConsentError::Revoked);
        }
        let (ok, muted, volume_pct, device_id, error_code): (bool, bool, u32, String, String) =
            reply
                .body()
                .deserialize()
                .map_err(|_| LiveConsentError::Unavailable)?;
        if !ok {
            return Err(LiveConsentError::from_code(&error_code));
        }
        Ok(LiveAudioInfo {
            muted,
            volume_pct,
            device_id,
        })
    }

    pub fn set_default_audio_muted(
        &mut self,
        device_id: &str,
        muted: bool,
        still_default: bool,
    ) -> Result<LiveMuteOutcome, LiveConsentError> {
        if !self.verify_owner() {
            self.revoked = true;
            return Err(LiveConsentError::Revoked);
        }
        let args = ((self.ticket.as_str(), device_id, muted, still_default),);
        let reply = self
            .call_with_timeout("SetDefaultAudioMuted", &args, CALL_TIMEOUT)
            .ok_or(LiveConsentError::Unavailable)?;
        if !self.verify_owner() {
            self.revoked = true;
            return Err(LiveConsentError::Revoked);
        }
        let (ok, changed, volume_pct, error_code): (bool, bool, u32, String) = reply
            .body()
            .deserialize()
            .map_err(|_| LiveConsentError::Unavailable)?;
        if !ok {
            return Err(LiveConsentError::from_code(&error_code));
        }
        Ok(LiveMuteOutcome {
            changed,
            volume_pct,
        })
    }

    pub fn revoke(&mut self) {
        if self.revoked {
            return;
        }
        self.revoked = true;
        if !self.shell.peer.current() {
            return;
        }
        let ticket = self.ticket.as_str();
        let connection = &self.connection;
        let shell = &self.shell;
        let _ = self.runtime.block_on(async {
            timeout(REVOKE_TIMEOUT, async {
                let bus = DBusProxy::new(connection).await.ok()?;
                if owner(&bus).await.as_ref() != Some(&shell.owner) {
                    return None;
                }
                shell
                    .call(connection, "RevokeLiveSession", &(ticket,))
                    .await
            })
            .await
        });
    }

    fn verify_owner(&self) -> bool {
        if !self.is_current() {
            return false;
        }
        let connection = &self.connection;
        let expected = &self.shell.owner;
        let check = self.runtime.block_on(async {
            timeout(CALL_TIMEOUT, async {
                let bus = DBusProxy::new(connection).await.ok()?;
                Some(owner(&bus).await.as_ref() == Some(expected))
            })
            .await
        });
        matches!(check, Ok(Some(true))) && self.is_current()
    }

    fn call_with_timeout<T: serde::Serialize + zbus::zvariant::DynamicType>(
        &self,
        method: &str,
        args: &T,
        limit: Duration,
    ) -> Option<zbus::Message> {
        let remaining = self.deadline.checked_duration_since(Instant::now())?;
        let budget = remaining.min(limit);
        let connection = &self.connection;
        let shell = &self.shell;
        self.runtime
            .block_on(async { timeout(budget, shell.call(connection, method, args)).await })
            .ok()
            .flatten()
    }
}

struct PromptTarget<'a> {
    address: Address,
    expected: &'a Path,
    client: Peer,
    socket: &'a UnixStream,
    isolation: &'a str,
    capabilities: &'a [String],
    duration_s: u64,
    deadline: Instant,
}

fn target_alive(target: &PromptTarget<'_>, shell: &Shell) -> bool {
    Instant::now() < target.deadline
        && target.client.current()
        && shell.peer.current()
        && quiet(target.socket, PollFlags::RDHUP)
}

async fn invoke_request_live_session(
    connection: &Connection,
    bus: &DBusProxy<'_>,
    shell: &Shell,
    target: &PromptTarget<'_>,
) -> Option<String> {
    if owner(bus).await.as_ref() != Some(&shell.owner) || !target_alive(target, shell) {
        return None;
    }
    let args = ((
        Fd::from(target.socket.as_fd()),
        target.isolation,
        target.capabilities,
        target.duration_s,
    ),);
    let reply = shell.call(connection, "RequestLiveSession", &args).await?;
    if owner(bus).await.as_ref() != Some(&shell.owner) || !target_alive(target, shell) {
        return None;
    }
    let (allowed, ticket): (bool, String) = reply.body().deserialize().ok()?;
    (allowed && !ticket.is_empty()).then_some(ticket)
}

async fn prompt_live_session(target: PromptTarget<'_>) -> Option<(Connection, Shell, String)> {
    let deadline = target.deadline;
    let connect = async {
        let connection = Builder::address(target.address.clone())
            .ok()?
            .build()
            .await
            .ok()?;
        let bus = DBusProxy::new(&connection).await.ok()?;
        let mut changes = bus
            .receive_name_owner_changed_with_args(&[(0, NAME)])
            .await
            .ok()?;
        let shell = Shell::resolve(&bus, target.expected).await?;
        let ticket = tokio::select! {
            biased;
            _ = poll_fn(|cx| std::pin::Pin::new(&mut changes).poll_next(cx)) => None,
            () = async {
                while target_alive(&target, &shell) {
                    sleep(Duration::from_millis(50)).await;
                }
            } => None,
            result = invoke_request_live_session(&connection, &bus, &shell, &target) => result,
        }?;
        Some((connection, shell, ticket))
    };
    timeout_at(deadline.into(), connect).await.ok()?
}
