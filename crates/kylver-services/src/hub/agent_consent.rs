// SPDX-License-Identifier: MIT

mod peer;

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::oneshot;
use zbus::{Connection, fdo, message::Header};

use super::{ServiceHub, ServiceHubInner, ServiceSlice, ShellSnapshot};
use peer::{Peer, connected};

const NAME: &str = "org.kylver.Shell.AgentConsent";
const PATH: &str = "/org/kylver/Shell/AgentConsent";
const TTL: Duration = Duration::from_secs(15);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub struct ConsentPrompt {
    id: u64,
    caller: String,
    decision: oneshot::Sender<bool>,
}

impl ConsentPrompt {
    pub fn channel(caller: String) -> (Self, oneshot::Receiver<bool>) {
        let (decision, receiver) = oneshot::channel();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        (
            Self {
                id,
                caller,
                decision,
            },
            receiver,
        )
    }

    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn caller(&self) -> &str {
        &self.caller
    }
    pub fn answer(self, allow: bool) {
        let _ = self.decision.send(allow);
    }
}

type Dismiss = Arc<dyn Fn(Option<u64>) + Send + Sync>;

struct AgentConsentService {
    hub: Weak<ServiceHubInner>,
    open: Box<dyn Fn(ConsentPrompt) -> bool + Send + Sync>,
    dismiss: Dismiss,
    active: AtomicU64,
    revocations: Arc<AtomicU64>,
}

fn blocked(snapshot: &ShellSnapshot) -> bool {
    !snapshot.compositor.is_connected()
        || snapshot.compositor.raw().locked
        || snapshot.polkit.active.is_some()
        || snapshot.portal_picker.active.is_some()
}

struct Pending<'a> {
    service: &'a AgentConsentService,
    id: u64,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        (self.service.dismiss)(Some(self.id));
        self.service.active.store(0, Ordering::Release);
    }
}

impl AgentConsentService {
    fn ready(&self) -> bool {
        self.hub.upgrade().is_some_and(|hub| {
            hub.session_running.load(Ordering::Acquire) && !blocked(&hub.snapshot_arc())
        })
    }

    async fn ask(&self, caller: String, valid: impl Fn() -> bool, ttl: Duration) -> bool {
        let initial = self.revocations.load(Ordering::Acquire);
        let safe =
            || self.ready() && valid() && self.revocations.load(Ordering::Acquire) == initial;
        let (prompt, mut decision) = ConsentPrompt::channel(caller);
        let id = prompt.id;
        if !safe()
            || self
                .active
                .compare_exchange(0, id, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return false;
        }
        let _guard = Pending { service: self, id };
        let end = tokio::time::Instant::now() + ttl;
        if !(self.open)(prompt) {
            return false;
        }
        while safe() && tokio::time::Instant::now() < end {
            tokio::select! {
                result = &mut decision => {
                    return result == Ok(true) && safe() && tokio::time::Instant::now() < end;
                },
                () = tokio::time::sleep(Duration::from_millis(100)) => {},
                () = tokio::time::sleep_until(end) => break,
            }
        }
        false
    }
}

#[zbus::interface(name = "org.kylver.Shell.AgentConsent")]
impl AgentConsentService {
    async fn request_audio_inspection(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        client_socket: zbus::zvariant::OwnedFd,
    ) -> fdo::Result<bool> {
        let broker = Peer::broker(conn, &header)
            .await
            .ok_or_else(|| fdo::Error::AccessDenied("trusted broker required".into()))?;
        let socket = UnixStream::from(OwnedFd::from(client_socket));
        let client = Peer::client(&socket)
            .ok_or_else(|| fdo::Error::InvalidArgs("invalid client".into()))?;
        let caller = client
            .label()
            .ok_or_else(|| fdo::Error::AccessDenied("unknown client".into()))?;
        Ok(self
            .ask(
                caller,
                || connected(&socket) && client.current() && broker.current(),
                TTL,
            )
            .await)
    }
}

struct Shutdown(Dismiss);
impl Drop for Shutdown {
    fn drop(&mut self) {
        (self.0)(None);
    }
}

impl ServiceHub {
    pub fn start_agent_consent(
        &self,
        open: impl Fn(ConsentPrompt) -> bool + Send + Sync + 'static,
        dismiss: impl Fn(Option<u64>) + Send + Sync + 'static,
    ) {
        if !self.is_session_services_running() {
            return;
        }
        let dismiss: Dismiss = Arc::new(dismiss);
        let revocations = Arc::new(AtomicU64::new(0));
        let service = AgentConsentService {
            revocations: Arc::clone(&revocations),
            hub: Arc::downgrade(&self.inner),
            open: Box::new(open),
            dismiss: Arc::clone(&dismiss),
            active: AtomicU64::new(0),
        };
        let shutdown = Shutdown(Arc::clone(&dismiss));
        self.subscribe_slices(
            &[
                ServiceSlice::Compositor,
                ServiceSlice::Polkit,
                ServiceSlice::PortalPicker,
            ],
            move |snap| {
                if blocked(snap) {
                    revocations.fetch_add(1, Ordering::Release);
                    dismiss(None);
                }
            },
        );
        self.record_task(self.spawn_task(async move {
            let _shutdown = shutdown;
            let Ok(conn) = Connection::session().await else {
                return;
            };
            if conn.object_server().at(PATH, service).await.is_ok()
                && conn.request_name(NAME).await.is_ok()
            {
                std::future::pending::<()>().await;
            }
        }));
    }
}

#[cfg(test)]
mod tests;
