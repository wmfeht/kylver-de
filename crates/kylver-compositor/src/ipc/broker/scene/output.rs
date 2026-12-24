// SPDX-License-Identifier: MIT

use std::{num::NonZeroU64, os::unix::net::UnixStream, time::Instant};

use kylver_core::{OutputCoreState, OutputId};
use kylver_protocol::ipc::broker::scene::{InspectOutput, OutputScene};

use super::{Channel, Event, KylverState, TrustedExecutable, VERSION, quiet, send};
use crate::output_registry::ManagedOutput;

fn session_ready(state: &KylverState) -> bool {
    if !state.shell.supports_protection() {
        return false;
    }
    if state.capture_blocked() {
        return false;
    }
    if !state.core.is_dpms_on() {
        return false;
    }
    !state.has_pending_dpms_apply()
}

fn output_ready(managed: &ManagedOutput, core: &OutputCoreState) -> bool {
    if !managed.is_independent() {
        return false;
    }
    if managed.pending_change.is_some() {
        return false;
    }
    if managed.info.scale_120 == 0 {
        return false;
    }
    core.is_independent()
}

fn rect_bounds(rect: kylver_core::Rect) -> [i32; 4] {
    [
        rect.x.round() as i32,
        rect.y.round() as i32,
        rect.width.max(0.0).round() as i32,
        rect.height.max(0.0).round() as i32,
    ]
}

pub(super) fn project_output(state: &KylverState, scope: InspectOutput) -> Option<OutputScene> {
    if scope.version != VERSION || !session_ready(state) {
        return None;
    }
    let output_id = OutputId(u32::try_from(scope.output.get()).ok()?);
    let managed = state.outputs.get(output_id)?;
    let core = state.core.output(output_id)?;
    if !output_ready(managed, core) {
        return None;
    }
    let insets = core.insets.clamped();
    Some(OutputScene {
        scope,
        structural_revision: state.structural_revision,
        output_id: u64::from(output_id.0),
        output_epoch: u64::from(state.output_management.serial()),
        bounds_logical: rect_bounds(core.logical_rect),
        usable_bounds_logical: rect_bounds(core.usable_global_rect()),
        exclusive_zones: [insets.top, insets.right, insets.bottom, insets.left],
        scale_120: managed.info.scale_120,
        transform: managed.info.transform % 4,
        active_workspace: core.active_workspace,
    })
}

pub(super) struct Lease {
    scene: OutputScene,
    shell_generation: u64,
    deadline: Instant,
    peer: Option<UnixStream>,
    badge_epoch: NonZeroU64,
}

impl Lease {
    pub(super) fn watching(&self) -> bool {
        self.peer.is_some()
    }

    fn badge_valid(&self, state: &KylverState) -> bool {
        state.broker_badge_epoch() == Some(self.badge_epoch) && state.broker_badge_presented()
    }

    fn validate(&self, state: &KylverState) -> Option<()> {
        if Instant::now() >= self.deadline {
            return None;
        }
        if state.shell.manager_connect_seq() != self.shell_generation {
            return None;
        }
        if !self.badge_valid(state) {
            return None;
        }
        (project_output(state, self.scene.scope) == Some(self.scene)).then_some(())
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
        scope: InspectOutput,
        peer: UnixStream,
        deadline: Instant,
    ) -> Self {
        Self {
            scene: OutputScene {
                scope,
                structural_revision: 0,
                output_id: scope.output.get(),
                output_epoch: 0,
                bounds_logical: [0, 0, 800, 600],
                usable_bounds_logical: [0, 0, 800, 600],
                exclusive_zones: [0; 4],
                scale_120: 120,
                transform: 0,
                active_workspace: 1,
            },
            shell_generation: 0,
            deadline,
            peer: Some(peer),
            badge_epoch: NonZeroU64::MIN,
        }
    }
}

pub(super) struct OutputPeer {
    pub(super) stream: UnixStream,
    pub(super) scope: InspectOutput,
}

impl Channel {
    pub(super) fn poll_output(&mut self, state: &KylverState, executable: &TrustedExecutable) {
        if let Some(mut lease) = self
            .output
            .take_if(|lease| lease.observe(state, executable).is_none())
        {
            lease.revoke();
        }
    }

    #[cfg(test)]
    pub(in crate::ipc::broker) fn grant_output_with_badge(
        &mut self,
        state: &KylverState,
        scope: InspectOutput,
        deadline: Instant,
    ) -> bool {
        self.cancel(state);
        if scope.version != VERSION || Instant::now() >= deadline {
            return false;
        }
        let Some(badge_epoch) = state
            .broker_badge_epoch()
            .filter(|_| state.broker_badge_presented())
        else {
            return false;
        };
        let Some(scene) = project_output(state, scope) else {
            return false;
        };
        self.output = Some(Lease {
            scene,
            shell_generation: state.shell.manager_connect_seq(),
            deadline,
            peer: None,
            badge_epoch,
        });
        true
    }

    pub(super) fn inspect_output(
        &mut self,
        state: &KylverState,
        mut request: OutputPeer,
        executable: &TrustedExecutable,
    ) {
        let Some(mut lease) = self
            .output
            .take_if(|lease| !lease.watching() && lease.scene.scope == request.scope)
        else {
            send(&mut request.stream, Event::Revoked);
            return;
        };
        if !quiet(&mut request.stream, executable) || lease.validate(state).is_none() {
            send(&mut request.stream, Event::Revoked);
            return;
        }
        if send(&mut request.stream, Event::Output(lease.scene)) {
            lease.peer = Some(request.stream);
            self.output = Some(lease);
        }
    }
}
