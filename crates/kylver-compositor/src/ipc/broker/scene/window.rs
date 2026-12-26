// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::broker::scene::InspectWindow;

use super::{Channel, Event, Instant, KylverState, TrustedExecutable, UnixStream, quiet, send};
use crate::state::window_scene::WindowProjection;

pub(super) struct Lease {
    projection: WindowProjection,
    deadline: Instant,
    peer: Option<UnixStream>,
}

impl Lease {
    pub(super) fn watching(&self) -> bool {
        self.peer.is_some()
    }

    fn validate(&self, state: &KylverState) -> Option<()> {
        if Instant::now() >= self.deadline {
            return None;
        }
        let fresh = state.window_scene(self.projection.scene.scope)?;
        (fresh == self.projection).then_some(())
    }

    fn observe(&mut self, state: &KylverState, executable: &TrustedExecutable) -> Option<()> {
        self.validate(state)?;
        let Some(peer) = &mut self.peer else {
            return Some(());
        };
        quiet(peer, executable).then_some(())
    }

    pub(super) fn revoke(&mut self) {
        if let Some(peer) = &mut self.peer {
            send(peer, Event::Revoked);
        }
    }

    #[cfg(test)]
    pub(super) fn dummy_for_test(
        scope: InspectWindow,
        peer: UnixStream,
        deadline: Instant,
    ) -> Self {
        Self {
            projection: WindowProjection::dummy_for_test(scope),
            deadline,
            peer: Some(peer),
        }
    }
}

impl Channel {
    pub(super) fn poll_window(&mut self, state: &KylverState, executable: &TrustedExecutable) {
        if let Some(mut lease) = self
            .window
            .take_if(|lease| lease.observe(state, executable).is_none())
        {
            lease.revoke();
        }
    }

    #[cfg(test)]
    pub(in crate::ipc::broker) fn grant_window(
        &mut self,
        state: &KylverState,
        scope: InspectWindow,
        deadline: Instant,
    ) -> bool {
        self.cancel(state);
        if scope.version != super::VERSION || Instant::now() >= deadline {
            return false;
        }
        self.window = state.window_scene(scope).map(|projection| Lease {
            projection,
            deadline,
            peer: None,
        });
        self.window.is_some()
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
        if !quiet(&mut peer, executable) || lease.validate(state).is_none() {
            send(&mut peer, Event::Revoked);
            return;
        }
        if send(&mut peer, Event::Window(lease.projection.scene)) {
            lease.peer = Some(peer);
            self.window = Some(lease);
        }
    }
}
