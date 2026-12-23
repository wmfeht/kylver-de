// SPDX-License-Identifier: MIT

use std::hash::{BuildHasher, RandomState};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{ErrorCode, Reply, Request, command::Cursor};
use kylver_protocol::ipc::broker::{
    TrustedExecutable,
    scene::{InspectPanel, PANEL_PROMPT_SECONDS, PANEL_READ_LIMIT, PANEL_READ_SECONDS, VERSION},
};
use rustix::event::PollFlags;
use tokio::{io::AsyncReadExt, sync::watch, time::sleep};

use super::{Peer, quiet};
use crate::grants::{Caller, Grants, Revocation};
use crate::panel::PanelInspection;
use crate::references::References;

const PROMPT_LIMIT: Duration = Duration::from_secs(PANEL_PROMPT_SECONDS);
const READ_WINDOW: Duration = Duration::from_secs(PANEL_READ_SECONDS);

#[derive(Clone)]
pub struct PanelStop(watch::Sender<bool>);

impl PanelStop {
    pub fn stop(&self) {
        self.0.send_replace(true);
    }
}

struct Client {
    peer: Peer,
    socket: UnixStream,
    caller: Caller,
    stop: PanelStop,
}

impl Client {
    fn pin(socket: UnixStream, session: String) -> Option<Self> {
        let peer = Peer::client(&socket)?;
        let caller = peer.caller(&socket, session)?;
        Some(Self {
            peer,
            socket,
            caller,
            stop: PanelStop(watch::channel(false).0),
        })
    }

    fn check(&self, deadline: Instant) -> Result<(), Revocation> {
        if !self.peer.current() || !quiet(&self.socket, PollFlags::RDHUP) {
            return Err(Revocation::Disconnect);
        }
        if *self.stop.0.borrow() {
            return Err(Revocation::Stop);
        }
        if Instant::now() >= deadline {
            return Err(Revocation::Timeout);
        }
        Ok(())
    }

    async fn run<T>(
        &self,
        deadline: Instant,
        work: impl Future<Output = T>,
    ) -> Result<T, Revocation> {
        let mut stop = self.stop.0.subscribe();
        tokio::pin!(work);
        loop {
            self.check(deadline)?;
            tokio::select! {
                biased;
                _ = stop.changed() => return Err(Revocation::Stop),
                () = tokio::time::sleep_until(deadline.into()) => return Err(Revocation::Timeout),
                result = &mut work => return self.check(deadline).map(|()| result),
                () = sleep(Duration::from_millis(20)) => {}
            }
        }
    }
}

pub struct PanelPrompt {
    pub scope: InspectPanel,
    pub shell_generation: u64,
    pub client: OwnedFd,
    pub decision: OwnedFd,
}

pub struct PendingPanel {
    approval: ApprovedPanel,
    decision: UnixStream,
    until: Instant,
}

impl PendingPanel {
    pub fn begin(
        client: UnixStream,
        scope: InspectPanel,
        shell_generation: u64,
        deadline: Instant,
    ) -> Option<(Self, PanelPrompt)> {
        if shell_generation == 0 || scope.version != VERSION {
            return None;
        }
        let until = deadline.min(Instant::now() + PROMPT_LIMIT);
        let session = format!("panel-{:016x}", RandomState::new().hash_one(0u8));
        let client = Client::pin(client, session)?;
        client.check(until).ok()?;
        let (decision, sender) = UnixStream::pair().ok()?;
        let prompt = PanelPrompt {
            scope,
            shell_generation,
            client: client.socket.try_clone().ok()?.into(),
            decision: sender.into(),
        };
        let approval = ApprovedPanel {
            client,
            scope,
            shell_generation,
            deadline,
        };
        Some((
            Self {
                approval,
                decision,
                until,
            },
            prompt,
        ))
    }

    pub fn stop_handle(&self) -> PanelStop {
        self.approval.client.stop.clone()
    }

    pub async fn approve(self) -> Option<ApprovedPanel> {
        let mut approval = self.approval;
        let decision = read_choice(self.decision);
        approval.client.run(self.until, decision).await.ok()??;
        approval.deadline = approval.deadline.min(Instant::now() + READ_WINDOW);
        Some(approval)
    }
}

async fn read_choice(socket: UnixStream) -> Option<()> {
    socket.set_nonblocking(true).ok()?;
    let mut rx = tokio::net::UnixStream::from_std(socket).ok()?;
    let allowed = rx.read_u8().await.ok()? == 1;
    (allowed && rx.read(&mut [0]).await.ok()? == 0).then_some(())
}

pub struct ApprovedPanel {
    client: Client,
    scope: InspectPanel,
    shell_generation: u64,
    deadline: Instant,
}

impl ApprovedPanel {
    pub async fn open(self, socket: &Path, compositor: TrustedExecutable) -> Option<PanelSession> {
        let open = PanelInspection::open(
            socket,
            compositor,
            self.scope,
            self.shell_generation,
            self.deadline,
        );
        let panel = self.client.run(self.deadline, open).await.ok()??;
        self.authorize(panel)
    }

    fn authorize(self, panel: PanelInspection) -> Option<PanelSession> {
        let caller = &self.client.caller;
        let mut refs = References::new(Grants::new(caller.clone(), self.deadline).ok()?);
        let consent = refs
            .request(
                caller,
                panel.access(),
                PANEL_READ_LIMIT,
                self.deadline,
                Instant::now(),
            )
            .ok()?;
        refs.decide(caller, consent, true, Instant::now()).ok()?;
        self.client.check(self.deadline).ok()?;
        Some(PanelSession {
            client: self.client,
            deadline: self.deadline,
            panel,
            refs,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PanelDelivery {
    Denied,
    Sent,
    StaleFrame,
}

pub struct PanelSession {
    client: Client,
    deadline: Instant,
    panel: PanelInspection,
    refs: References,
}

impl PanelSession {
    pub async fn request_bar(
        socket: &UnixStream,
        session: String,
        deadline: Instant,
    ) -> Option<Self> {
        use kylver_protocol::ipc::{broker::scene::path, default_socket_path};
        std::env::var_os("KYLVER_SOCKET").filter(|path| Path::new(path).is_absolute())?;
        let compositor = TrustedExecutable::sibling("kylver", None)?;
        let scene_path = path(&default_socket_path());
        let client = Client::pin(socket.try_clone().ok()?, session)?;
        let until = deadline.min(Instant::now() + PROMPT_LIMIT + Duration::from_secs(3));
        let request = crate::scene::SceneWatch::consent_bar(
            &scene_path,
            compositor,
            &client.socket,
            deadline,
        );
        let (watch, tree) = client.run(until, request).await.ok()??;
        let scene = *watch.current()?;
        let approval = ApprovedPanel {
            client,
            scope: scene.scope,
            shell_generation: scene.shell_generation,
            deadline: deadline.min(Instant::now() + READ_WINDOW),
        };
        let panel = PanelInspection::new(scene.scope, scene.shell_generation, watch, tree).ok()?;
        approval.authorize(panel)
    }

    pub async fn deliver(&mut self, request: Request) -> io::Result<PanelDelivery> {
        let id = request.id.clone();
        let (mut reply, snapshot) = match self.pending_reply(request).await {
            Ok(result) => result,
            Err(ErrorCode::Denied | ErrorCode::Revoked) => return Ok(PanelDelivery::Denied),
            Err(code) => (Reply::failure(id, code, "panel query failed"), None),
        };
        let Ok((frame, publish)) =
            self.panel
                .delivery_frame(&mut self.refs, &mut reply, snapshot, || {
                    self.client.check(self.deadline).is_ok()
                })
        else {
            return Ok(PanelDelivery::Denied);
        };
        super::write_once(&self.client.socket, &frame)?;
        self.panel.publish(publish);
        if reply.error.is_some_and(|e| e.code == ErrorCode::StaleFrame) && reply.fields.is_empty() {
            return Ok(PanelDelivery::StaleFrame);
        }
        Ok(PanelDelivery::Sent)
    }

    pub fn surface(&self) -> &str {
        self.panel.surface()
    }

    pub async fn query(&mut self, request: Request) -> Result<Reply, ErrorCode> {
        let (reply, snapshot) = self.pending_reply(request).await?;
        self.panel.publish(snapshot);
        Ok(reply)
    }

    async fn pending_reply(
        &mut self,
        request: Request,
    ) -> Result<(Reply, Option<Cursor>), ErrorCode> {
        let query = self
            .panel
            .pending_reply(&mut self.refs, &self.client.caller, request);
        match self.client.run(self.deadline, query).await {
            Ok(result) => result,
            Err(reason) => {
                self.refs.revoke(reason);
                Err(ErrorCode::Revoked)
            }
        }
    }
}
