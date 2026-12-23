// SPDX-License-Identifier: MIT

#[cfg(debug_assertions)]
mod audio;
mod peer;

use kylver_protocol::ipc::broker::scene::PANEL_PROMPT_SECONDS;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
#[cfg(debug_assertions)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use zbus::{Connection, fdo, message::Header};

use super::{ServiceHub, ServiceHubInner, ServiceSlice, ShellSnapshot};
use peer::{Peer, connected};

const NAME: &str = "org.kylver.Shell.AgentConsent";
const PATH: &str = "/org/kylver/Shell/AgentConsent";
const TTL: Duration = Duration::from_secs(15);
const PANEL_TTL: Duration = Duration::from_secs(PANEL_PROMPT_SECONDS);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
struct PanelClient {
    purpose: ConsentPurpose,
    socket: UnixStream,
    peer: Peer,
    deadline: Instant,
}

impl PanelClient {
    fn current(&self) -> bool {
        self.peer.current() && connected(&self.socket) && Instant::now() < self.deadline
    }
}

#[derive(Clone, Debug)]
pub enum ConsentPurpose {
    Audio,
    StatusBar {
        output: String,
    },
    #[cfg(debug_assertions)]
    FocusedWindow {
        output: String,
    },
    #[cfg(debug_assertions)]
    FocusedWindowUpdates {
        output: String,
    },
    #[cfg(debug_assertions)]
    XWaylandWindow {
        output: String,
    },
    #[cfg(debug_assertions)]
    XWaylandWindowUpdates {
        output: String,
    },
    #[cfg(debug_assertions)]
    Launcher {
        output: String,
    },
}

impl ConsentPurpose {
    pub const fn prompt_timeout(&self) -> Duration {
        match self {
            Self::Audio => TTL,
            Self::StatusBar { .. } => PANEL_TTL,
            #[cfg(debug_assertions)]
            Self::FocusedWindow { .. }
            | Self::FocusedWindowUpdates { .. }
            | Self::XWaylandWindow { .. }
            | Self::XWaylandWindowUpdates { .. }
            | Self::Launcher { .. } => PANEL_TTL,
        }
    }
}

#[derive(Debug)]
pub struct ConsentPrompt {
    panel: Option<Arc<PanelClient>>,
    id: u64,
    caller: String,
    decision: oneshot::Sender<bool>,
    #[cfg(debug_assertions)]
    explicit_denial: Option<Arc<AtomicBool>>,
}

impl ConsentPrompt {
    pub fn channel(caller: String) -> (Self, oneshot::Receiver<bool>) {
        Self::new(caller, None)
    }

    #[cfg(debug_assertions)]
    fn track_audio_denial(mut self) -> Self {
        if kylver_protocol::ipc::broker::scene::audio_demo_requested() {
            self.explicit_denial = Some(Arc::new(AtomicBool::new(false)));
        }
        self
    }

    pub fn panel_for_client(
        socket: &UnixStream,
        output: &str,
    ) -> Option<(Self, oneshot::Receiver<bool>)> {
        Self::for_output(socket, output, |output| ConsentPurpose::StatusBar {
            output,
        })
    }

    #[cfg(debug_assertions)]
    pub fn window_for_client(
        socket: &UnixStream,
        output: &str,
    ) -> Option<(Self, oneshot::Receiver<bool>)> {
        Self::for_output(socket, output, |output| ConsentPurpose::FocusedWindow {
            output,
        })
    }

    #[cfg(debug_assertions)]
    pub fn window_updates_for_client(
        socket: &UnixStream,
        output: &str,
    ) -> Option<(Self, oneshot::Receiver<bool>)> {
        Self::for_output(socket, output, |output| {
            ConsentPurpose::FocusedWindowUpdates { output }
        })
    }

    #[cfg(debug_assertions)]
    pub fn xwayland_window_for_client(
        socket: &UnixStream,
        output: &str,
    ) -> Option<(Self, oneshot::Receiver<bool>)> {
        Self::for_output(socket, output, |output| ConsentPurpose::XWaylandWindow {
            output,
        })
    }

    #[cfg(debug_assertions)]
    pub fn xwayland_window_updates_for_client(
        socket: &UnixStream,
        output: &str,
    ) -> Option<(Self, oneshot::Receiver<bool>)> {
        Self::for_output(socket, output, |output| {
            ConsentPurpose::XWaylandWindowUpdates { output }
        })
    }

    #[cfg(debug_assertions)]
    pub fn launcher_for_client(
        socket: &UnixStream,
        output: &str,
    ) -> Option<(Self, oneshot::Receiver<bool>)> {
        Self::for_output(socket, output, |output| ConsentPurpose::Launcher { output })
    }

    fn for_output(
        socket: &UnixStream,
        output: &str,
        purpose: impl FnOnce(String) -> ConsentPurpose,
    ) -> Option<(Self, oneshot::Receiver<bool>)> {
        if !(1..=32).contains(&output.len())
            || !output.as_bytes()[0].is_ascii_alphanumeric()
            || !output
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return None;
        }
        socket.local_addr().ok()?.as_pathname()?;
        let peer = Peer::client(socket)?;
        let caller = peer.label()?;
        let panel = PanelClient {
            purpose: purpose(output.to_owned()),
            socket: socket.try_clone().ok()?,
            peer,
            deadline: Instant::now() + PANEL_TTL,
        };
        let (prompt, receiver) = Self::new(caller, Some(Arc::new(panel)));
        prompt.current().then_some((prompt, receiver))
    }

    fn new(caller: String, panel: Option<Arc<PanelClient>>) -> (Self, oneshot::Receiver<bool>) {
        let (decision, receiver) = oneshot::channel();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        (
            Self {
                id,
                panel,
                caller,
                decision,
                #[cfg(debug_assertions)]
                explicit_denial: None,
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
    pub fn purpose(&self) -> ConsentPurpose {
        match &self.panel {
            Some(panel) => panel.purpose.clone(),
            None => ConsentPurpose::Audio,
        }
    }

    pub fn current_check(&self) -> impl Fn() -> bool + use<> {
        let panel = self.panel.clone();
        move || panel.as_deref().is_none_or(PanelClient::current)
    }

    pub fn current(&self) -> bool {
        self.panel.as_deref().is_none_or(PanelClient::current)
    }

    pub fn deny_by_user(self) {
        #[cfg(debug_assertions)]
        if let Some(denial) = &self.explicit_denial {
            denial.store(true, Ordering::Release);
        }
        self.answer(false);
    }

    pub fn answer(self, allow: bool) {
        let approved = allow && self.current();
        let _ = self.decision.send(approved);
    }
}

type Dismiss = Arc<dyn Fn(Option<u64>) + Send + Sync>;

struct AgentConsentService {
    hub: Weak<ServiceHubInner>,
    open: Box<dyn Fn(ConsentPrompt) -> bool + Send + Sync>,
    dismiss: Dismiss,
    active: AtomicU64,
    revocations: Arc<AtomicU64>,
    #[cfg(debug_assertions)]
    tickets: audio::Tickets,
}

fn blocked(snapshot: &ShellSnapshot) -> bool {
    !snapshot.compositor.is_connected()
        || snapshot.compositor.raw().locked
        || snapshot.polkit.active.is_some()
        || snapshot.portal_picker.active.is_some()
}

struct Caller {
    broker: Peer,
    client: Peer,
    socket: UnixStream,
}

impl Caller {
    async fn authenticate(
        conn: &Connection,
        header: &Header<'_>,
        client_socket: zbus::zvariant::OwnedFd,
    ) -> fdo::Result<(String, Self)> {
        let broker = Peer::broker(conn, header)
            .await
            .ok_or_else(|| fdo::Error::AccessDenied("trusted broker required".into()))?;
        let socket = UnixStream::from(OwnedFd::from(client_socket));
        let client = Peer::client(&socket)
            .ok_or_else(|| fdo::Error::InvalidArgs("invalid client".into()))?;
        let caller = client
            .label()
            .ok_or_else(|| fdo::Error::AccessDenied("unknown client".into()))?;
        Ok((
            caller,
            Self {
                broker,
                client,
                socket,
            },
        ))
    }

    fn current(&self) -> bool {
        connected(&self.socket) && self.client.current() && self.broker.current()
    }
}

struct Pending<'a> {
    service: &'a AgentConsentService,
    id: u64,
    #[cfg(debug_assertions)]
    epoch: u64,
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
        self.prompt(caller, valid, ttl).await.is_some()
    }

    async fn prompt(
        &self,
        caller: String,
        valid: impl Fn() -> bool,
        ttl: Duration,
    ) -> Option<Pending<'_>> {
        let initial = self.revocations.load(Ordering::Acquire);
        let safe =
            || self.ready() && valid() && self.revocations.load(Ordering::Acquire) == initial;
        let (prompt, mut decision) = ConsentPrompt::channel(caller);
        #[cfg(debug_assertions)]
        let prompt = prompt.track_audio_denial();
        #[cfg(debug_assertions)]
        let explicit_denial = prompt.explicit_denial.clone();
        let id = prompt.id;
        if !safe()
            || self
                .active
                .compare_exchange(0, id, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return None;
        }
        let guard = Pending {
            service: self,
            id,
            #[cfg(debug_assertions)]
            epoch: initial,
        };
        #[cfg(debug_assertions)]
        self.tickets.replace_prompt(id);
        let end = tokio::time::Instant::now() + ttl;
        if !(self.open)(prompt) {
            return None;
        }
        while safe() && tokio::time::Instant::now() < end {
            tokio::select! {
                result = &mut decision => {
                    let answer = result.ok()?;
                    if !safe() || tokio::time::Instant::now() >= end {
                        return None;
                    }
                    #[cfg(debug_assertions)]
                    if !answer && explicit_denial.is_some_and(|d| d.load(Ordering::Acquire)) {
                        eprintln!("Audio demo denied by user");
                    }
                    return answer.then_some(guard);
                },
                () = tokio::time::sleep(Duration::from_millis(100)) => {},
                () = tokio::time::sleep_until(end) => break,
            }
        }
        None
    }
}

// zbus still advertises methods hidden individually with cfg.
#[cfg(not(debug_assertions))]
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
            #[cfg(debug_assertions)]
            tickets: audio::Tickets::default(),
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
