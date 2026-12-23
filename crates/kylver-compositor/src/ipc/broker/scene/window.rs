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

    fn current(&self, state: &KylverState) -> bool {
        Instant::now() < self.deadline
            && state.window_scene(self.projection.scene.scope).as_ref() == Some(&self.projection)
    }

    pub(super) fn poll(&mut self, state: &KylverState, executable: &TrustedExecutable) -> bool {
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
