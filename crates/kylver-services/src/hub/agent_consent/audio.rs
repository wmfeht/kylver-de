// SPDX-License-Identifier: MIT

use futures_util::StreamExt;
use kylver_protocol::ipc::broker::scene::{AUDIO_DEMO_TICKET_SECONDS, audio_demo_requested};
use std::sync::Mutex;
use tokio::time::{Instant, sleep, sleep_until};

use super::*;
use crate::pipewire::PipeWireService;

#[zbus::interface(name = "org.kylver.Shell.AgentConsent")]
impl AgentConsentService {
    async fn request_audio_inspection(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        client_socket: zbus::zvariant::OwnedFd,
    ) -> fdo::Result<bool> {
        let (label, caller) = Caller::authenticate(conn, &header, client_socket).await?;
        Ok(self.ask(label, || caller.current(), TTL).await)
    }

    async fn begin_audio_inspection(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        client_socket: zbus::zvariant::OwnedFd,
    ) -> fdo::Result<u64> {
        let owner = header.sender().ok_or_else(denied)?;
        let (label, caller) = Caller::authenticate(conn, &header, client_socket).await?;
        let watch = BrokerWatch::start(conn, owner).await?;
        self.begin_audio(watch, label, caller).await
    }

    async fn read_audio_inspection(
        &self,
        #[zbus(header)] header: Header<'_>,
        ticket: u64,
    ) -> fdo::Result<(bool, u32)> {
        let sender = header.sender().ok_or_else(denied)?;
        let hub = self.hub.upgrade().ok_or_else(denied)?;
        self.read_audio(sender.as_str(), ticket, &hub.pipewire)
            .await
    }

    async fn request_live_session(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        request: (zbus::zvariant::OwnedFd, String, Vec<String>, u64),
    ) -> fdo::Result<(bool, String)> {
        let (client_socket, isolation, capabilities, duration_s) = request;
        self.request_live_session_impl(
            conn,
            &header,
            live::LiveSessionArgs {
                client_socket,
                isolation,
                capabilities,
                duration_s,
            },
        )
        .await
    }

    async fn inspect_default_audio(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        ticket: String,
    ) -> fdo::Result<(bool, bool, u32, String, String)> {
        self.inspect_default_audio_impl(conn, &header, ticket).await
    }

    async fn set_default_audio_muted(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        request: (String, String, bool, bool),
    ) -> fdo::Result<(bool, bool, u32, String)> {
        let (ticket, device_id, muted, still_default) = request;
        self.set_default_audio_muted_impl(
            conn,
            &header,
            live::MuteAudioArgs {
                ticket,
                device_id,
                muted,
                still_default,
            },
        )
        .await
    }

    async fn revoke_live_session(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        ticket: String,
    ) -> fdo::Result<()> {
        self.revoke_live_session_impl(conn, &header, ticket).await
    }
}

fn ticket_lifetime(rehearsal: bool) -> Duration {
    Duration::from_secs(if rehearsal {
        AUDIO_DEMO_TICKET_SECONDS
    } else {
        3
    })
}

fn denied() -> fdo::Error {
    fdo::Error::AccessDenied("audio inspection unavailable".into())
}

struct BrokerWatch {
    owner: String,
    alive: oneshot::Sender<()>,
}

impl BrokerWatch {
    async fn start(conn: &Connection, owner: &zbus::names::UniqueName<'_>) -> fdo::Result<Self> {
        let bus = fdo::DBusProxy::new(conn).await?;
        let mut changes = bus
            .receive_name_owner_changed_with_args(&[(0, owner.as_str())])
            .await?;
        if !bus.name_has_owner(owner.clone().into()).await? {
            return Err(denied());
        }
        let (alive, done) = oneshot::channel();
        tokio::spawn(async move {
            tokio::select! {
                _ = changes.next() => {}
                _ = done => {}
            }
        });
        Ok(Self {
            owner: owner.to_string(),
            alive,
        })
    }

    fn current(&self, caller: &Caller) -> bool {
        !self.alive.is_closed() && caller.current()
    }
}

struct Ticket {
    id: u64,
    epoch: u64,
    until: Instant,
    watch: BrokerWatch,
    caller: Caller,
}

#[derive(Default)]
pub(super) struct Tickets {
    latest: AtomicU64,
    slot: Arc<Mutex<Option<Arc<Ticket>>>>,
}

impl Tickets {
    pub(super) fn replace_prompt(&self, id: u64) {
        self.latest.store(id, Ordering::Release);
        let previous = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(previous);
    }

    fn issue(&self, ticket: Ticket, revocations: Arc<AtomicU64>) -> fdo::Result<u64> {
        let ticket = Arc::new(ticket);
        let id = ticket.id;
        let until = ticket.until;
        let weak = Arc::downgrade(&ticket);
        let slot = Arc::downgrade(&self.slot);
        *self.slot.lock().map_err(|_| denied())? = Some(ticket);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = sleep_until(until) => break,
                    () = sleep(Duration::from_millis(100)) => {}
                }
                let Some(current) = weak.upgrade() else {
                    return;
                };
                if current.epoch != revocations.load(Ordering::Acquire)
                    || !current.watch.current(&current.caller)
                {
                    break;
                }
            }
            let Some(slot) = slot.upgrade() else { return };
            let expired = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take_if(|pending| pending.id == id);
            drop(expired);
        });
        Ok(id)
    }

    fn consume(&self, owner: &str, id: u64) -> fdo::Result<Arc<Ticket>> {
        self.slot
            .lock()
            .map_err(|_| denied())?
            .take_if(|ticket| ticket.id == id && ticket.watch.owner == owner)
            .ok_or_else(denied)
    }
}

impl AgentConsentService {
    async fn begin_audio(
        &self,
        watch: BrokerWatch,
        label: String,
        caller: Caller,
    ) -> fdo::Result<u64> {
        let Some(approval) = self.prompt(label, || watch.current(&caller), TTL).await else {
            return Ok(0);
        };
        let ticket = Ticket {
            id: approval.id,
            watch,
            epoch: approval.epoch,
            until: Instant::now() + ticket_lifetime(audio_demo_requested()),
            caller,
        };
        self.tickets.issue(ticket, Arc::clone(&self.revocations))
    }

    fn authorized(&self, ticket: &Ticket) -> bool {
        self.ready()
            && ticket.watch.current(&ticket.caller)
            && self.active.load(Ordering::Acquire) == 0
            && self.revocations.load(Ordering::Acquire) == ticket.epoch
            && self.tickets.latest.load(Ordering::Acquire) == ticket.id
            && Instant::now() < ticket.until
    }

    async fn read_audio(
        &self,
        owner: &str,
        id: u64,
        pipewire: &PipeWireService,
    ) -> fdo::Result<(bool, u32)> {
        let ticket = self.tickets.consume(owner, id)?;
        tokio::select! {
            biased;
            () = sleep_until(ticket.until) => Err(denied()),
            () = async { while self.authorized(&ticket) { sleep(Duration::from_millis(50)).await; } } => Err(denied()),
            result = pipewire.inspect_default_output() => result.filter(|_| self.authorized(&ticket)).ok_or_else(denied),
        }
    }
}

#[cfg(test)]
mod tests;
