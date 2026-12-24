// SPDX-License-Identifier: MIT

mod updates;

use std::{num::NonZeroU64, time::Duration};

use kylver_protocol::ipc::broker::scene::InspectWindow;

#[cfg(debug_assertions)]
use super::consent::Receipt;
use super::{Channel, Event, Instant, KylverState, TrustedExecutable, UnixStream, quiet, send};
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
    #[cfg(debug_assertions)]
    pub(super) receipt: Option<Receipt>,
    badge_epoch: Option<NonZeroU64>,
    updates: Option<(FocusedWindow, Updates)>,
}

impl Lease {
    #[cfg(debug_assertions)]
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
            badge_epoch: None,
        })
    }

    pub(super) fn watching(&self) -> bool {
        self.peer.is_some()
    }

    fn gate_valid(&self, state: &KylverState) -> bool {
        #[cfg(debug_assertions)]
        if self
            .receipt
            .as_ref()
            .is_some_and(|receipt| !receipt.current(state))
        {
            return false;
        }
        let Some(epoch) = self.badge_epoch else {
            return true;
        };
        state.broker_badge_epoch() == Some(epoch) && state.broker_badge_presented()
    }

    fn validate(&mut self, state: &KylverState) -> Option<()> {
        if Instant::now() >= self.deadline || !self.gate_valid(state) {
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
            #[cfg(debug_assertions)]
            receipt: None,
            badge_epoch: None,
            updates: None,
        }
    }
}

#[cfg(test)]
impl StopHover {
    pub(super) fn dummy_for_test(deadline: Instant) -> Self {
        Self {
            epoch: NonZeroU64::MIN,
            shell_generation: 0,
            deadline,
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
                #[cfg(debug_assertions)]
                receipt: None,
                badge_epoch: None,
                updates: None,
            });
        }
    }

    #[cfg(test)]
    pub(in crate::ipc::broker) fn grant_window_with_badge(
        &mut self,
        state: &KylverState,
        scope: InspectWindow,
        deadline: Instant,
    ) -> bool {
        self.cancel(state);
        if scope.version != super::VERSION || Instant::now() >= deadline {
            return false;
        }
        let Some(badge_epoch) = state
            .broker_badge_epoch()
            .filter(|_| state.broker_badge_presented())
        else {
            return false;
        };
        let Some(projection) = state.window_scene(scope) else {
            return false;
        };
        self.window = Some(Lease {
            projection,
            deadline,
            peer: None,
            #[cfg(debug_assertions)]
            receipt: None,
            badge_epoch: Some(badge_epoch),
            updates: None,
        });
        true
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
