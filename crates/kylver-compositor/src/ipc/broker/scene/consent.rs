// SPDX-License-Identifier: MIT

mod prompt;
mod target;

use std::num::NonZeroU64;
use std::os::fd::{AsFd, OwnedFd};
use std::time::Duration;

use kylver_protocol::ipc::broker::scene::{PANEL_PROMPT_SECONDS, PANEL_READ_SECONDS};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::geteuid;

use super::*;
pub(super) use prompt::Prompt;
use prompt::Scope;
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
    pub(super) fn launcher(&self) -> bool {
        self.caller.target.launcher.is_some()
    }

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
    scope: Scope,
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
        request: Prompt,
        window_kind: Option<crate::state::window_scene::WindowKind>,
        executable: &TrustedExecutable,
    ) -> Option<Self> {
        let (target, previous_frame) =
            Target::ready(state, matches!(request, Prompt::Launcher(_)))?;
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
        let scope = request.resolve(state, &caller.target, window_kind)?;
        let peer = pending.peer.try_clone().ok()?;
        let (socket, reply) = UnixStream::pair().ok()?;
        socket.set_nonblocking(true).ok()?;
        if !scope.request(state, bar, caller.socket.as_fd(), reply.as_fd()) {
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
                self.scope.committed();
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
        if let Scope::Window { target, .. } = &self.scope
            && !target.current(state)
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
        Some(state.broker_badge_presented() && self.caller.target.settled(state)?)
    }

    fn activate(self, channel: &mut Channel, state: &KylverState) -> Option<()> {
        let deadline = self.approved? + Duration::from_secs(PANEL_READ_SECONDS);
        let receipt = Receipt {
            caller: self.caller,
            epoch: self.badge?,
            refresh_deadline: None,
        };
        let scope = match self.scope {
            Scope::Window {
                scope,
                target,
                updates,
            } => {
                channel.window = window::Lease::approved(
                    state,
                    scope,
                    receipt,
                    deadline,
                    self.peer,
                    updates.then_some(target),
                );
                return Some(());
            }
            Scope::Bar(scope) | Scope::Launcher(scope) => scope,
        };
        let lease = Lease {
            scope,
            revision: state.structural_revision,
            generation: receipt.caller.target.generation,
            deadline,
        };
        let scene = lease.observe(state)?;
        let deadline = self.deadline.min(Instant::now() + HANDSHAKE);
        let reply = observation::Reply::request(state, scope, deadline)?;
        channel.watch = Some(Watch {
            peer: self.peer,
            lease,
            scene,
            observation: Some(reply),
            receipt: Some(receipt),
        });
        Some(())
    }
}

impl Channel {
    pub(in crate::ipc::broker) fn consent_ready(&self, state: &KylverState) -> bool {
        if !self.allow_consent && self.window_consent.is_none() && !self.allow_launcher_consent {
            return true;
        }
        let Some((target, _)) = Target::ready(state, self.allow_launcher_consent) else {
            return false;
        };
        self.window_consent.is_none_or(|kind| {
            state
                .focused_inspection_window(target.output, kind)
                .is_some()
                && state
                    .shell
                    .panel(target.bar)
                    .and_then(|bar| state.shell.window_consent_manager(bar, kind))
                    .is_some()
        })
    }

    pub(super) fn consent_badge(&self) -> bool {
        self.stop_hover.is_some()
            || self.consent.as_ref().is_some_and(|c| c.badge.is_some())
            || self.watch.as_ref().is_some_and(|w| w.receipt.is_some())
            || self.window.as_ref().is_some_and(|w| w.receipt.is_some())
    }

    pub(super) fn prompt(
        &mut self,
        state: &KylverState,
        mut pending: Pending,
        request: Prompt,
        executable: &TrustedExecutable,
    ) {
        if request.enabled(self)
            && self.consent.is_none()
            && !self.shows_badge()
            && !state.broker_activity
            && pending.eligible.is_some()
            && pending.eligible == activity::Context::current(state)
            && let Some(prompt) = Consent::request(
                state,
                &mut pending,
                request,
                self.window_consent,
                executable,
            )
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
            Some(true) => {
                consent.activate(self, state);
            }
        }
    }
}
