// SPDX-License-Identifier: MIT

mod target;

use std::num::NonZeroU64;
use std::os::fd::{AsFd, OwnedFd};
use std::time::Duration;

use kylver_protocol::ipc::broker::scene::{ConsentBar, PANEL_PROMPT_SECONDS, PANEL_READ_SECONDS};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::geteuid;

use super::*;
use target::Target;

struct Caller {
    socket: OwnedFd,
    target: Target,
}

impl Caller {
    fn connected(&self) -> bool {
        matches!(
            poll(
                &mut [PollFd::new(&self.socket, PollFlags::RDHUP)],
                Some(&Timespec::default())
            ),
            Ok(0)
        )
    }
}

pub(super) struct Receipt {
    caller: Caller,
    epoch: NonZeroU64,
    pub(super) refresh_deadline: Option<Instant>,
}

impl Receipt {
    fn invalidate_frame(&mut self, peer: &mut UnixStream, end: Instant) -> Option<Instant> {
        let deadline = if let Some(deadline) = self.refresh_deadline {
            deadline
        } else {
            if !send(peer, Event::Refreshing) {
                return None;
            }
            let deadline = end.min(Instant::now() + HANDSHAKE);
            self.refresh_deadline = Some(deadline);
            deadline
        };
        (Instant::now() < deadline).then_some(deadline)
    }

    pub(super) fn current(&self, state: &KylverState) -> bool {
        state.broker_badge_epoch() == Some(self.epoch)
            && state.broker_badge_presented()
            && self.caller.connected()
            && self
                .caller
                .target
                .current(state)
                .is_some_and(|modal| !modal.visible)
    }
}

impl Watch {
    pub(super) fn refresh(&mut self, state: &KylverState) -> Option<()> {
        let (scene, panel) = self.snapshot(state)?;
        let receipt = self.receipt.as_mut()?;
        let pending = panel.pending_commit.is_some();
        if !pending && scene == self.scene && receipt.refresh_deadline.is_none() {
            return Some(());
        }
        let deadline = receipt.invalidate_frame(&mut self.peer, self.lease.deadline)?;
        if pending
            || state
                .shell
                .pending_frame_dones
                .iter()
                .any(|&(id, _, _)| id == panel.id)
        {
            return Some(());
        }
        self.observation = Some(observation::Reply::request(state, scene.scope, deadline)?);
        self.scene = scene;
        receipt.refresh_deadline = None;
        Some(())
    }
}

struct Decision {
    socket: UnixStream,
    affirmative: bool,
}

impl Decision {
    fn approved(&mut self) -> Option<bool> {
        let mut bytes = [0; 2];
        match self.socket.read(&mut bytes) {
            Ok(1) if !self.affirmative && bytes[0] == 1 => {
                self.affirmative = true;
                self.approved()
            }
            Ok(0) if self.affirmative => Some(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Some(false),
            _ => None,
        }
    }
}

#[derive(PartialEq)]
enum Modal {
    Waiting(Option<u32>),
    Presented,
    Hidden,
}

pub(super) struct Consent {
    peer: UnixStream,
    caller: Caller,
    scope: InspectPanel,
    decision: Decision,
    deadline: Instant,
    modal: Modal,
    approved: Option<Instant>,
    badge: Option<NonZeroU64>,
}

impl Consent {
    fn request(
        state: &KylverState,
        pending: &mut Pending,
        request: ConsentBar,
        executable: &TrustedExecutable,
    ) -> Option<Self> {
        let (target, previous_frame) = Target::ready(state)?;
        let bar = state.shell.panel(target.bar)?;
        let client = pending.client.take()?;
        let caller = Caller {
            socket: client,
            target,
        };
        if !caller.connected()
            || rustix::net::sockopt::socket_peercred(&caller.socket)
                .ok()?
                .uid
                != geteuid()
            || !quiet(&mut pending.peer, executable)
        {
            return None;
        }
        let scope = InspectPanel {
            version: VERSION,
            panel: bar.id.0.try_into().ok()?,
            grant: request.status_bar,
        };
        let peer = pending.peer.try_clone().ok()?;
        let (socket, reply) = UnixStream::pair().ok()?;
        socket.set_nonblocking(true).ok()?;
        if !state
            .shell
            .request_panel_consent(bar, caller.socket.as_fd(), reply.as_fd())
        {
            return None;
        }
        Some(Self {
            peer,
            caller,
            scope,
            decision: Decision {
                socket,
                affirmative: false,
            },
            deadline: Instant::now() + Duration::from_secs(PANEL_PROMPT_SECONDS),
            modal: Modal::Waiting(previous_frame),
            approved: None,
            badge: None,
        })
    }

    pub(super) fn revoke(&mut self) {
        send(&mut self.peer, Event::Revoked);
    }

    fn displayed(&mut self, modal: &ShellPanelRecord) -> Option<()> {
        if modal.visible {
            if self.modal == Modal::Hidden || !modal.protection.blocked() {
                return None;
            }
            if let Modal::Waiting(previous) = self.modal
                && modal.last_frame_seq.is_some()
                && modal.last_frame_seq != previous
            {
                self.modal = Modal::Presented;
                tracing::info!("Protected status bar prompt committed");
            }
        } else if self.modal == Modal::Presented {
            self.modal = Modal::Hidden;
        }
        Some(())
    }

    fn poll(&mut self, state: &mut KylverState, executable: &TrustedExecutable) -> Option<bool> {
        if Instant::now() >= self.deadline
            || !self.caller.connected()
            || !quiet(&mut self.peer, executable)
        {
            return None;
        }
        let modal = self.caller.target.current(state)?;
        self.displayed(modal)?;
        if self.approved.is_none() {
            if !self.decision.approved()? {
                return Some(false);
            }
            if matches!(self.modal, Modal::Waiting(_)) {
                return None;
            }
            let now = Instant::now();
            self.approved = Some(now);
            self.deadline = now + Duration::from_secs(2);
        }
        // The decision stream can arrive before Wayland has hidden the protected prompt.
        if self.modal != Modal::Hidden || state.capture_blocked() {
            return Some(false);
        }
        if self.badge.is_none() {
            state.show_panel_inspection_badge();
            self.badge = Some(state.broker_badge_epoch()?);
        }
        if state.broker_badge_epoch() != self.badge {
            return None;
        }
        Some(
            state.broker_badge_presented()
                && state
                    .shell
                    .panel(self.caller.target.bar)?
                    .pending_commit
                    .is_none(),
        )
    }

    fn watch(self, state: &KylverState) -> Option<Watch> {
        let lease = Lease {
            scope: self.scope,
            revision: state.structural_revision,
            generation: self.caller.target.generation,
            deadline: self.approved? + Duration::from_secs(PANEL_READ_SECONDS),
        };
        let scene = lease.observe(state)?;
        let deadline = self.deadline.min(Instant::now() + HANDSHAKE);
        let reply = observation::Reply::request(state, self.scope, deadline)?;
        Some(Watch {
            peer: self.peer,
            lease,
            scene,
            observation: Some(reply),
            receipt: Some(Receipt {
                caller: self.caller,
                epoch: self.badge?,
                refresh_deadline: None,
            }),
        })
    }
}

impl Channel {
    pub(in crate::ipc::broker) fn panel_ready(&self, state: &KylverState) -> bool {
        !self.allow_consent || Target::ready(state).is_some()
    }

    pub(super) fn bar_badge(&self) -> bool {
        self.consent.as_ref().is_some_and(|c| c.badge.is_some())
            || self.watch.as_ref().is_some_and(|w| w.receipt.is_some())
    }

    pub(super) fn prompt(
        &mut self,
        state: &KylverState,
        mut pending: Pending,
        request: ConsentBar,
        executable: &TrustedExecutable,
    ) {
        if self.allow_consent
            && self.consent.is_none()
            && !self.shows_badge()
            && !state.broker_activity
            && pending.eligible.is_some()
            && pending.eligible == activity::Context::current(state)
            && let Some(prompt) = Consent::request(state, &mut pending, request, executable)
        {
            self.consent = Some(prompt);
        } else {
            send(&mut pending.peer, Event::Revoked);
        }
    }

    pub(super) fn poll_consent(&mut self, state: &mut KylverState, executable: &TrustedExecutable) {
        let Some(mut consent) = self.consent.take() else {
            return;
        };
        match consent.poll(state, executable) {
            None => consent.revoke(),
            Some(false) => self.consent = Some(consent),
            Some(true) => self.watch = consent.watch(state),
        }
    }
}
