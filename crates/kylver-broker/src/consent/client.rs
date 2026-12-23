// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::broker::scene::{
    PANEL_PROMPT_SECONDS, PANEL_READ_LIMIT, PANEL_READ_SECONDS,
};
use rustix::event::PollFlags;
use tokio::{sync::watch, time::sleep};

use super::{Peer, quiet};
use crate::grants::{Access, Caller, Grants, Revocation};
use crate::references::References;

pub(super) const PROMPT_LIMIT: Duration = Duration::from_secs(PANEL_PROMPT_SECONDS);
pub(super) const READ_WINDOW: Duration = Duration::from_secs(PANEL_READ_SECONDS);

#[derive(Clone)]
pub struct PanelStop(watch::Sender<bool>);

impl PanelStop {
    pub fn stop(&self) {
        self.0.send_replace(true);
    }
}

pub(super) struct Client {
    peer: Peer,
    pub(super) socket: UnixStream,
    pub(super) caller: Caller,
    pub(super) stop: PanelStop,
}

impl Client {
    pub(super) fn pin(socket: UnixStream, session: String) -> Option<Self> {
        let peer = Peer::client(&socket)?;
        let caller = peer.caller(&socket, session)?;
        Some(Self {
            peer,
            socket,
            caller,
            stop: PanelStop(watch::channel(false).0),
        })
    }

    pub(super) fn check(&self, deadline: Instant) -> Result<(), Revocation> {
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

    pub(super) async fn run<T>(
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

    pub(super) fn authorize(&self, access: Access, deadline: Instant) -> Option<References> {
        let mut refs = References::new(Grants::new(self.caller.clone(), deadline).ok()?);
        let consent = refs
            .request(
                &self.caller,
                access,
                PANEL_READ_LIMIT,
                deadline,
                Instant::now(),
            )
            .ok()?;
        refs.decide(&self.caller, consent, true, Instant::now())
            .ok()?;
        self.check(deadline).ok()?;
        Some(refs)
    }
}
