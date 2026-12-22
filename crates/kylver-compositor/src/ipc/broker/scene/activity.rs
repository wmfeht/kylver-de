// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;
use std::time::Duration;

use kylver_protocol::ipc::broker::scene::ShowActivity;

use super::{
    Channel, Event, Instant, KylverState, Pending, TrustedExecutable, UnixStream, quiet, send,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Context {
    generation: u64,
    revision: u64,
}

impl Context {
    pub(super) fn current(state: &KylverState) -> Option<Self> {
        (!state.capture_blocked() && state.shell.supports_protection()).then(|| Self {
            generation: state.shell.manager_connect_seq(),
            revision: state.structural_revision,
        })
    }
}

pub(super) struct Activity {
    peer: UnixStream,
    context: Context,
    id: NonZeroU64,
    epoch: NonZeroU64,
    handshake: Instant,
    until: Instant,
    sent: bool,
}

impl Channel {
    pub(super) fn show(
        &mut self,
        state: &mut KylverState,
        mut pending: Pending,
        request: ShowActivity,
    ) {
        // A poll must clear the previous activation before a new epoch can be stamped.
        let Some(context) = pending.eligible else {
            send(&mut pending.peer, Event::Revoked);
            return;
        };
        if self.consent.is_some()
            || self.shows_badge()
            || state.broker_activity
            || Context::current(state) != Some(context)
        {
            send(&mut pending.peer, Event::Revoked);
            return;
        }
        state.set_broker_activity(true);
        let Some(epoch) = state.broker_badge_epoch() else {
            state.set_broker_activity(false);
            send(&mut pending.peer, Event::Revoked);
            return;
        };
        self.activity = Some(Activity {
            peer: pending.peer,
            context,
            id: request.activity,
            epoch,
            handshake: pending.deadline,
            until: Instant::now() + Duration::from_secs(3),
            sent: false,
        });
    }
}

impl Activity {
    pub(super) fn active(&self, state: &KylverState) -> bool {
        let deadline = if self.sent {
            self.until
        } else {
            self.handshake
        };
        state.broker_badge_epoch() == Some(self.epoch)
            && (!self.sent || state.broker_badge_presented())
            && Context::current(state) == Some(self.context)
            && Instant::now() < deadline
    }

    fn current(&mut self, state: &KylverState, executable: &TrustedExecutable) -> bool {
        quiet(&mut self.peer, executable) && self.active(state)
    }

    pub(super) fn presented(
        &mut self,
        state: &KylverState,
        executable: &TrustedExecutable,
    ) -> bool {
        self.sent && self.current(state, executable)
    }

    pub(super) fn revoke(&mut self) {
        send(&mut self.peer, Event::Revoked);
    }

    pub(super) fn poll(&mut self, state: &KylverState, executable: &TrustedExecutable) -> bool {
        if !self.current(state, executable) {
            self.revoke();
            return false;
        }
        if !self.sent && state.broker_badge_presented() {
            self.sent = send(&mut self.peer, Event::Presented { activity: self.id });
            return self.sent;
        }
        true
    }
}
