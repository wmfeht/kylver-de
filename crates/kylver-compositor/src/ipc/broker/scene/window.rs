// SPDX-License-Identifier: MIT

use std::{num::NonZeroU64, time::Duration};

use kylver_protocol::ipc::broker::scene::InspectWindow;

use super::{
    Channel, Event, Instant, KylverState, TrustedExecutable, UnixStream, consent::Receipt, quiet,
    send,
};
use crate::state::window_scene::WindowProjection;

// Entering STOP can change the pointer target. Retire the watch immediately but
// keep the presented button under the pointer so its click cannot reach the app.
pub(super) struct StopHover {
    epoch: NonZeroU64,
    shell_generation: u64,
    deadline: Instant,
}

impl StopHover {
    fn current(&self, state: &KylverState) -> bool {
        Instant::now() < self.deadline
            && state.shell.manager_connect_seq() == self.shell_generation
            && state.shell.supports_protection()
            && state.broker_badge_epoch() == Some(self.epoch)
            && state.broker_badge_presented()
            && state.broker_badge_contains(state.pointer_location)
    }
}

pub(super) struct Lease {
    projection: WindowProjection,
    deadline: Instant,
    peer: Option<UnixStream>,
    pub(super) receipt: Option<Receipt>,
}

impl Lease {
    pub(super) fn approved(
        state: &KylverState,
        scope: InspectWindow,
        receipt: Receipt,
        deadline: Instant,
        mut peer: UnixStream,
    ) -> Option<Self> {
        let projection = state.window_scene(scope)?;
        if !projection.scene.focused || Instant::now() >= deadline || !receipt.current(state) {
            return None;
        }
        send(&mut peer, Event::Window(projection.scene)).then_some(Self {
            projection,
            deadline,
            peer: Some(peer),
            receipt: Some(receipt),
        })
    }

    pub(super) fn watching(&self) -> bool {
        self.peer.is_some()
    }

    fn current(&self, state: &KylverState) -> bool {
        Instant::now() < self.deadline
            && self
                .receipt
                .as_ref()
                .is_none_or(|receipt| receipt.current(state))
            && state.window_scene(self.projection.scene.scope).as_ref() == Some(&self.projection)
    }

    fn stop_hover(&self, state: &KylverState) -> Option<StopHover> {
        let hover = StopHover {
            epoch: state.broker_badge_epoch()?,
            shell_generation: self.projection.shell_generation,
            // Leave time for a press even when the watch expires during the motion.
            deadline: self.deadline.max(Instant::now() + Duration::from_secs(1)),
        };
        hover.current(state).then_some(hover)
    }

    fn poll(&mut self, state: &KylverState, executable: &TrustedExecutable) -> bool {
        if self.current(state)
            && self
                .peer
                .as_mut()
                .is_none_or(|peer| quiet(peer, executable))
        {
            return true;
        }
        self.revoke();
        false
    }

    pub(super) fn revoke(&mut self) {
        if let Some(peer) = &mut self.peer {
            send(peer, Event::Revoked);
        }
    }
}

impl Channel {
    pub(super) fn poll_window(&mut self, state: &KylverState, executable: &TrustedExecutable) {
        self.stop_hover.take_if(|hover| !hover.current(state));
        if let Some(lease) = self.window.take_if(|lease| !lease.poll(state, executable)) {
            self.stop_hover = lease.stop_hover(state);
        }
    }

    #[cfg(test)]
    pub(in crate::ipc::broker) fn grant_window(
        &mut self,
        state: &KylverState,
        scope: InspectWindow,
        deadline: Instant,
    ) {
        self.cancel(state);
        if scope.version == super::VERSION && Instant::now() < deadline {
            self.window = state.window_scene(scope).map(|projection| Lease {
                projection,
                deadline,
                peer: None,
                receipt: None,
            });
        }
    }

    pub(super) fn inspect_window(
        &mut self,
        state: &KylverState,
        mut peer: UnixStream,
        scope: InspectWindow,
        executable: &TrustedExecutable,
    ) {
        let Some(mut lease) = self
            .window
            .take_if(|lease| !lease.watching() && lease.projection.scene.scope == scope)
        else {
            send(&mut peer, Event::Revoked);
            return;
        };
        if !quiet(&mut peer, executable) || !lease.current(state) {
            send(&mut peer, Event::Revoked);
            return;
        }
        if send(&mut peer, Event::Window(lease.projection.scene)) {
            lease.peer = Some(peer);
            self.window = Some(lease);
        }
    }
}
