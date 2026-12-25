// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kylver_protocol::ipc::broker::live::{
    normalize_isolation, validate_capabilities, validate_duration_s,
};
use zbus::{Connection, fdo, message::Header};

use super::{AgentConsentService, Caller, ConsentPurpose, TTL};
use crate::pipewire::PipeWireService;

const LIVE_MAX_ACTIVE_TICKETS: usize = 64;
const CAP_AUDIO_INSPECT: &str = "audio.inspect";
const CAP_AUDIO_SET_MUTED: &str = "audio.set_muted";
const ERR_REVOKED: &str = "revoked";
const ERR_DENIED: &str = "denied";
const ERR_INVALID: &str = "invalid_argument";
const ERR_STALE: &str = "stale_target";
const ERR_UNAVAILABLE: &str = "unavailable";

pub(super) struct LiveSessionArgs {
    pub(super) client_socket: zbus::zvariant::OwnedFd,
    pub(super) isolation: String,
    pub(super) capabilities: Vec<String>,
    pub(super) duration_s: u64,
}

pub(super) struct MuteAudioArgs {
    pub(super) ticket: String,
    pub(super) device_id: String,
    pub(super) muted: bool,
    pub(super) still_default: bool,
}

struct MuteTarget<'a> {
    current: &'a crate::pipewire::DefaultOutputInfo,
    muted: bool,
}

struct TicketCheck<'a> {
    token: &'a str,
    broker_owner: &'a str,
    capability: &'a str,
}

pub(super) struct ValidatedLiveRequest {
    isolation: String,
    capabilities: Vec<String>,
    duration_s: u64,
}

impl ValidatedLiveRequest {
    pub(super) fn parse(
        isolation: &str,
        capabilities: Vec<String>,
        duration_s: u64,
    ) -> fdo::Result<Self> {
        let isolation =
            normalize_isolation(isolation).map_err(|msg| fdo::Error::InvalidArgs(msg.into()))?;
        validate_capabilities(&capabilities).map_err(|msg| fdo::Error::InvalidArgs(msg.into()))?;
        let duration_s =
            validate_duration_s(duration_s).map_err(|msg| fdo::Error::InvalidArgs(msg.into()))?;
        Ok(Self {
            isolation: isolation.to_owned(),
            capabilities,
            duration_s,
        })
    }

    fn into_purpose(self) -> ConsentPurpose {
        ConsentPurpose::LiveSession {
            isolation: self.isolation,
            capabilities: self.capabilities,
            duration_s: self.duration_s,
        }
    }
}

pub(super) struct LiveTicket {
    prompt_id: u64,
    broker_owner: String,
    caller_pid: i32,
    capabilities: HashSet<String>,
    deadline: Instant,
    revoked: bool,
    revocation_epoch: u64,
    caller: Caller,
}

impl LiveTicket {
    fn can_issue(&self, now: Instant, current_epoch: u64) -> bool {
        !self.revoked
            && self.caller_pid > 0
            && self.revocation_epoch == current_epoch
            && now < self.deadline
            && self.caller.current()
    }

    fn is_live(&self, now: Instant, epoch: u64, broker_owner: &str) -> bool {
        self.can_issue(now, epoch) && self.broker_owner == broker_owner
    }
}

#[derive(Default)]
pub(super) struct LiveTickets {
    entries: Mutex<HashMap<String, LiveTicket>>,
}

impl LiveTickets {
    pub(super) fn issue(
        &self,
        ticket: LiveTicket,
        revocations: &AtomicU64,
    ) -> fdo::Result<Option<String>> {
        let now = Instant::now();
        let token = generate_ticket_token()
            .map_err(|_| fdo::Error::Failed("unable to generate live session ticket".into()))?;
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_epoch = revocations.load(Ordering::Acquire);
        if !ticket.can_issue(now, current_epoch) {
            return Ok(None);
        }
        prune_entries(&mut map, now, current_epoch);
        if map.len() >= LIVE_MAX_ACTIVE_TICKETS {
            return Err(fdo::Error::LimitsExceeded(
                "too many active live sessions".into(),
            ));
        }
        map.insert(token.clone(), ticket);
        Ok(Some(token))
    }

    fn authorize(&self, check: &TicketCheck<'_>, epoch: u64) -> Result<(), &'static str> {
        let now = Instant::now();
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_entries(&mut map, now, epoch);
        let Some(ticket) = map.get(check.token) else {
            return Err(ERR_REVOKED);
        };
        if !ticket.is_live(now, epoch, check.broker_owner) {
            return Err(ERR_REVOKED);
        }
        if !ticket.capabilities.contains(check.capability) {
            return Err(ERR_DENIED);
        }
        Ok(())
    }

    pub(super) fn revoke(&self, token: &str, broker_owner: &str) -> Option<u64> {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches = map
            .get(token)
            .is_some_and(|ticket| ticket.broker_owner == broker_owner);
        if !matches {
            return None;
        }
        let mut ticket = map.remove(token)?;
        ticket.revoked = true;
        Some(ticket.prompt_id)
    }

    pub(super) fn revoke_all(&self) {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.clear();
    }
}

fn prune_entries(map: &mut HashMap<String, LiveTicket>, now: Instant, epoch: u64) {
    map.retain(|_, ticket| ticket.can_issue(now, epoch));
}

fn generate_ticket_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    let mut urandom = File::open("/dev/urandom")?;
    urandom.read_exact(&mut bytes)?;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

async fn authenticate_broker_owner(conn: &Connection, header: &Header<'_>) -> fdo::Result<String> {
    let _broker = super::peer::Peer::broker(conn, header)
        .await
        .ok_or_else(|| fdo::Error::AccessDenied("trusted broker required".into()))?;
    header
        .sender()
        .map(std::string::ToString::to_string)
        .ok_or_else(|| fdo::Error::AccessDenied("trusted broker required".into()))
}

struct PendingSession {
    broker_owner: String,
    label: String,
    caller: Caller,
}

impl AgentConsentService {
    pub(super) async fn request_live_session_impl(
        &self,
        conn: &Connection,
        header: &Header<'_>,
        args: LiveSessionArgs,
    ) -> fdo::Result<(bool, String)> {
        let broker_owner = header
            .sender()
            .map(std::string::ToString::to_string)
            .ok_or_else(|| fdo::Error::AccessDenied("trusted broker required".into()))?;
        let (label, caller) = Caller::authenticate(conn, header, args.client_socket).await?;
        let request =
            ValidatedLiveRequest::parse(&args.isolation, args.capabilities, args.duration_s)?;
        let pending = PendingSession {
            broker_owner,
            label,
            caller,
        };
        self.request_live_session_with_caller(pending, request)
            .await
    }

    fn approval_is_current(&self, epoch: u64, caller: &Caller) -> bool {
        self.ready() && self.revocations.load(Ordering::Acquire) == epoch && caller.current()
    }

    async fn request_live_session_with_caller(
        &self,
        pending: PendingSession,
        request: ValidatedLiveRequest,
    ) -> fdo::Result<(bool, String)> {
        let capabilities: HashSet<String> = request.capabilities.iter().cloned().collect();
        let duration = Duration::from_secs(request.duration_s);
        let purpose = request.into_purpose();
        let prompt_request = super::PromptRequest {
            caller: pending.label,
            purpose,
            ttl: TTL,
        };
        let Some(approval) = self
            .prompt_with_purpose(prompt_request, || pending.caller.current())
            .await
        else {
            return Ok((false, String::new()));
        };
        if !self.approval_is_current(approval.epoch, &pending.caller) {
            return Ok((false, String::new()));
        }
        let ticket = LiveTicket {
            prompt_id: approval.id,
            broker_owner: pending.broker_owner,
            caller_pid: pending.caller.client.raw_pid(),
            capabilities,
            deadline: Instant::now() + duration,
            revoked: false,
            revocation_epoch: approval.epoch,
            caller: pending.caller,
        };
        let Some(token) = self.live_tickets.issue(ticket, &self.revocations)? else {
            return Ok((false, String::new()));
        };
        Ok((true, token))
    }

    fn check_live_ticket(&self, check: &TicketCheck<'_>) -> Result<(), &'static str> {
        if !self.ready() {
            return Err(ERR_REVOKED);
        }
        let epoch = self.revocations.load(Ordering::Acquire);
        self.live_tickets.authorize(check, epoch)
    }

    pub(super) async fn inspect_default_audio_impl(
        &self,
        conn: &Connection,
        header: &Header<'_>,
        ticket: String,
    ) -> fdo::Result<(bool, bool, u32, String, String)> {
        let owner = authenticate_broker_owner(conn, header).await?;
        let hub = self
            .hub
            .upgrade()
            .ok_or_else(|| fdo::Error::AccessDenied("session unavailable".into()))?;
        Ok(self
            .inspect_default_audio_inner(&owner, &ticket, &hub.pipewire)
            .await)
    }

    async fn inspect_default_audio_inner(
        &self,
        broker_owner: &str,
        ticket: &str,
        pipewire: &PipeWireService,
    ) -> (bool, bool, u32, String, String) {
        let check = TicketCheck {
            token: ticket,
            broker_owner,
            capability: CAP_AUDIO_INSPECT,
        };
        if let Err(code) = self.check_live_ticket(&check) {
            return (false, false, 0, String::new(), code.to_owned());
        }
        let Some(info) = pipewire.inspect_default_output_detail().await else {
            return (false, false, 0, String::new(), ERR_UNAVAILABLE.to_owned());
        };
        if let Err(code) = self.check_live_ticket(&check) {
            return (false, false, 0, String::new(), code.to_owned());
        }
        (
            true,
            info.muted,
            info.volume_pct,
            info.device_id,
            String::new(),
        )
    }

    pub(super) async fn set_default_audio_muted_impl(
        &self,
        conn: &Connection,
        header: &Header<'_>,
        args: MuteAudioArgs,
    ) -> fdo::Result<(bool, bool, u32, String)> {
        let owner = authenticate_broker_owner(conn, header).await?;
        let hub = self
            .hub
            .upgrade()
            .ok_or_else(|| fdo::Error::AccessDenied("session unavailable".into()))?;
        Ok(self
            .set_default_audio_muted_inner(&owner, &args, &hub.pipewire)
            .await)
    }

    async fn set_default_audio_muted_inner(
        &self,
        broker_owner: &str,
        args: &MuteAudioArgs,
        pipewire: &PipeWireService,
    ) -> (bool, bool, u32, String) {
        let check = TicketCheck {
            token: &args.ticket,
            broker_owner,
            capability: CAP_AUDIO_SET_MUTED,
        };
        if let Err(code) = self.check_live_ticket(&check) {
            return (false, false, 0, code.to_owned());
        }
        if args.device_id.is_empty() {
            return (false, false, 0, ERR_INVALID.to_owned());
        }
        if !args.still_default {
            return (false, false, 0, ERR_STALE.to_owned());
        }
        let Some(current) = pipewire.inspect_default_output_detail().await else {
            return (false, false, 0, ERR_UNAVAILABLE.to_owned());
        };
        if current.device_id != args.device_id {
            return (false, false, 0, ERR_STALE.to_owned());
        }
        if let Err(code) = self.check_live_ticket(&check) {
            return (false, false, 0, code.to_owned());
        }
        if current.muted == args.muted {
            return (true, false, current.volume_pct, String::new());
        }
        let target = MuteTarget {
            current: &current,
            muted: args.muted,
        };
        self.apply_mute_change(&check, target, pipewire).await
    }

    async fn apply_mute_change(
        &self,
        check: &TicketCheck<'_>,
        target: MuteTarget<'_>,
        pipewire: &PipeWireService,
    ) -> (bool, bool, u32, String) {
        if pipewire
            .set_muted(target.current.node_id, target.muted)
            .await
            .is_err()
        {
            return (false, false, 0, ERR_UNAVAILABLE.to_owned());
        }
        let Some(after) = pipewire.inspect_default_output_detail().await else {
            return (false, false, 0, ERR_UNAVAILABLE.to_owned());
        };
        if let Err(code) = self.check_live_ticket(check) {
            return (false, false, 0, code.to_owned());
        }
        if after.device_id != target.current.device_id {
            return (false, false, 0, ERR_STALE.to_owned());
        }
        if after.muted != target.muted {
            return (false, false, after.volume_pct, ERR_UNAVAILABLE.to_owned());
        }
        (true, true, after.volume_pct, String::new())
    }

    pub(super) async fn revoke_live_session_impl(
        &self,
        conn: &Connection,
        header: &Header<'_>,
        ticket: String,
    ) -> fdo::Result<()> {
        let owner = authenticate_broker_owner(conn, header).await?;
        self.revoke_live_session_inner(&owner, &ticket);
        Ok(())
    }

    fn revoke_live_session_inner(&self, broker_owner: &str, ticket: &str) {
        if let Some(prompt_id) = self.live_tickets.revoke(ticket, broker_owner) {
            (self.dismiss)(Some(prompt_id));
        }
    }
}

#[cfg(test)]
mod tests;
