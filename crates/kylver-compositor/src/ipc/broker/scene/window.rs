// SPDX-License-Identifier: MIT

mod updates;

use std::{num::NonZeroU64, time::Duration};

use kylver_protocol::ipc::broker::scene::InspectWindow;

use super::{
    Channel, Event, Instant, KylverState, TrustedExecutable, UnixStream, consent::Receipt, quiet,
    send,
};
use crate::state::window_scene::{FocusedWindow, WindowProjection};
use updates::Updates;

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
    updates: Option<(FocusedWindow, Updates)>,
}

impl Lease {
    pub(super) fn approved(
        state: &KylverState,
        scope: InspectWindow,
        receipt: Receipt,
        deadline: Instant,
        mut peer: UnixStream,
        update_target: Option<FocusedWindow>,
    ) -> Option<Self> {
        let projection = state.window_scene(scope)?;
        if !projection.scene.focused || Instant::now() >= deadline || !receipt.current(state) {
            return None;
        }
        let mut updates = update_target.map(|target| (target, Updates::new()));
        let event = match &mut updates {
            Some((_, reads)) => reads.reply(projection.scene)?,
            None => Event::Window(projection.scene),
        };
        send(&mut peer, event).then_some(Self {
            updates,
            projection,
            deadline,
            peer: Some(peer),
            receipt: Some(receipt),
        })
    }

    pub(super) fn watching(&self) -> bool {
        self.peer.is_some()
    }

    fn validate(&mut self, state: &KylverState) -> Option<()> {
        if Instant::now() >= self.deadline
            || self
                .receipt
                .as_ref()
                .is_some_and(|receipt| !receipt.current(state))
        {
            return None;
        }
        let fresh = state.window_scene(self.projection.scene.scope)?;
        let Some((target, reads)) = &mut self.updates else {
            return (fresh == self.projection).then_some(());
        };
        if !target.current(state) || fresh.scene.output_epoch != self.projection.scene.output_epoch
        {
            return None;
        }
        if fresh != self.projection {
            reads.changed()?;
            self.projection = fresh;
        }
        Some(())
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

    fn observe(&mut self, state: &KylverState, executable: &TrustedExecutable) -> Option<()> {
        self.validate(state)?;
        let Some(peer) = &mut self.peer else {
            return Some(());
        };
        match &mut self.updates {
            None => quiet(peer, executable).then_some(()),
            Some((_, reads)) => {
                executable.authenticates(&*peer).then_some(())?;
                reads.poll(peer, self.projection.scene)
            }
        }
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
        if let Some(mut lease) = self
            .window
            .take_if(|lease| lease.observe(state, executable).is_none())
        {
            lease.revoke();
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
                updates: None,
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
