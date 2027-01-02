// SPDX-License-Identifier: MIT

mod apply;
mod countdown;
mod popover;
mod topology;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::time::Instant;

pub use apply::{DisplayApply, DisplayEdit, HdrPersistence};
pub use countdown::{ConfirmationCountdown, DISPLAY_CONFIRMATION_TIMEOUT};
pub use popover::{
    HdrNoticePlacement, HdrPopoverCoordinator, HdrPopoverEvent, HdrPopoverRequest,
    HdrPopoverTarget, HdrPopoverVerb, HdrPromptStatus,
};
pub use topology::{DisplayMode, DisplayTopology, OutputDiff, OutputTopology};

use crate::output::OutputId;
use crate::power::PowerState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedDisplay<P> {
    pub topology: DisplayTopology<P>,
    pub countdown: ConfirmationCountdown,
    pub awaiting: BTreeSet<OutputId>,
    pub touched: BTreeSet<OutputId>,
    pub prompt: Option<PromptRequest>,
    announced_secs: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptRequest {
    pub generation: u64,
    pub preferred: OutputId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackReason {
    UserRevert,
    Timeout,
    Hotplug,
    ApplyFailed { output: OutputId, message: String },
    ExternalChange,
    Shutdown,
}

impl RollbackReason {
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        match self {
            Self::Hotplug => Some("Displays changed; unconfirmed display settings were reverted"),
            Self::ApplyFailed { message, .. } => Some(message),
            Self::UserRevert | Self::Timeout | Self::ExternalChange | Self::Shutdown => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayAction<P> {
    Apply(DisplayApply<P>),
    Confirm { output: OutputId },
    Revert { output: OutputId },
    Tick { now: Instant },
    Hotplug { disconnected: Vec<OutputId> },
    ApplyFailed { output: OutputId, message: String },
    BackendSettled,
    NormalizeMode { output: OutputId, mode: DisplayMode },
    Observe(DisplayTopology<P>),
    SessionPaused { now: Instant },
    SessionResumed { now: Instant },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayEffect<P> {
    ApplyToBackend(Vec<OutputDiff<P>>),
    Persist(Vec<PersistedOutput<P>>),
    Countdown {
        outputs: Vec<(OutputId, String)>,
        remaining_secs: u8,
    },
    Settled {
        outputs: Vec<(OutputId, String)>,
        rollback: Option<RollbackReason>,
    },
    Rejected(DisplayRejection),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedOutput<P> {
    pub id: OutputId,
    pub topology: OutputTopology<P>,
    pub hdr: HdrPersistence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayRejection {
    NothingPending,
    SessionInactive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SettledSiblings {
    confirmed: bool,
    outputs: BTreeSet<OutputId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InFlightCommit<P> {
    previous: DisplayTopology<P>,
    touched: BTreeSet<OutputId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayTransaction<P> {
    committed: DisplayTopology<P>,
    staged: Option<StagedDisplay<P>>,
    in_flight: Option<InFlightCommit<P>>,
    settled_siblings: Option<SettledSiblings>,
    session_active: bool,
    revision: u64,
    rollbacks: u64,
    prompt_generation: u64,
}

impl<P> Default for DisplayTransaction<P> {
    fn default() -> Self {
        Self {
            committed: DisplayTopology::default(),
            staged: None,
            in_flight: None,
            settled_siblings: None,
            session_active: true,
            revision: 0,
            rollbacks: 0,
            prompt_generation: 0,
        }
    }
}

impl<P: Clone + PartialEq> DisplayTransaction<P> {
    pub fn reduce(&mut self, action: DisplayAction<P>) -> Vec<DisplayEffect<P>> {
        match action {
            DisplayAction::Apply(apply) => self.apply(apply),
            DisplayAction::Confirm { output } => self.confirm(output),
            DisplayAction::Revert { output } => self.revert(output),
            DisplayAction::Tick { now } => self.tick(now),
            DisplayAction::Hotplug { disconnected } => self.hotplug(&disconnected),
            DisplayAction::ApplyFailed { output, message } => self.apply_failed(output, message),
            DisplayAction::BackendSettled => {
                self.in_flight = None;
                Vec::new()
            }
            DisplayAction::NormalizeMode { output, mode } => {
                self.normalize_mode(output, mode);
                Vec::new()
            }
            DisplayAction::Observe(live) => self.observe(live),
            DisplayAction::SessionPaused { now } => self.pause(now),
            DisplayAction::SessionResumed { now } => self.resume(now),
            DisplayAction::Shutdown => self.rollback(RollbackReason::Shutdown),
        }
    }

    #[must_use]
    pub const fn committed(&self) -> &DisplayTopology<P> {
        &self.committed
    }

    #[must_use]
    pub const fn staged(&self) -> Option<&StagedDisplay<P>> {
        self.staged.as_ref()
    }

    #[must_use]
    pub fn effective(&self) -> &DisplayTopology<P> {
        self.staged
            .as_ref()
            .map_or(&self.committed, |staged| &staged.topology)
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub const fn rollback_count(&self) -> u64 {
        self.rollbacks
    }

    #[must_use]
    pub const fn is_session_active(&self) -> bool {
        self.session_active
    }

    #[must_use]
    pub fn is_awaiting(&self, output: OutputId) -> bool {
        self.staged
            .as_ref()
            .is_some_and(|staged| staged.awaiting.contains(&output))
    }

    #[must_use]
    pub fn remaining_secs(&self, output: OutputId, now: Instant) -> Option<u8> {
        let staged = self.staged.as_ref()?;
        staged
            .awaiting
            .contains(&output)
            .then(|| staged.countdown.remaining_secs(now))
    }

    #[must_use]
    pub fn prompt_target(&self, power: &PowerState) -> Option<OutputId> {
        let staged = self.staged.as_ref()?;
        let preferred = staged.prompt?.preferred;
        let candidates: Vec<OutputId> = std::iter::once(preferred)
            .chain(staged.awaiting.iter().copied())
            .filter(|id| staged.awaiting.contains(id))
            .collect();
        let visible = |id: &&OutputId| {
            staged
                .topology
                .get(**id)
                .is_some_and(OutputTopology::is_independent)
        };
        let powered = |id: &&OutputId| {
            staged
                .topology
                .desired_power(**id, power)
                .is_some_and(|desired| !desired.is_clamshell_disabled())
        };
        candidates
            .iter()
            .filter(visible)
            .find(powered)
            .or_else(|| candidates.iter().find(visible))
            .or_else(|| candidates.first())
            .copied()
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn record_rollback(&mut self) {
        self.bump();
        self.rollbacks = self.rollbacks.wrapping_add(1);
    }

    fn participants(&self) -> BTreeSet<OutputId> {
        let Some(staged) = &self.staged else {
            return BTreeSet::new();
        };
        let mut ids = self.committed.changed_outputs(&staged.topology);
        ids.extend(staged.awaiting.iter().copied());
        ids
    }

    fn check_settlement(
        &mut self,
        output: OutputId,
        confirmed: bool,
    ) -> Result<(), Vec<DisplayEffect<P>>> {
        let mut participants = self.participants();
        if participants.remove(&output) {
            self.settled_siblings = Some(SettledSiblings {
                confirmed,
                outputs: participants,
            });
            return Ok(());
        }
        // Clients that predate batched transactions settle each pending output in turn.
        let repeated = self
            .settled_siblings
            .as_mut()
            .is_some_and(|s| s.confirmed == confirmed && s.outputs.remove(&output));
        if repeated {
            Err(Vec::new())
        } else {
            Err(vec![DisplayEffect::Rejected(
                DisplayRejection::NothingPending,
            )])
        }
    }

    fn confirm(&mut self, output: OutputId) -> Vec<DisplayEffect<P>> {
        if !self.session_active && self.participants().contains(&output) {
            return vec![DisplayEffect::Rejected(DisplayRejection::SessionInactive)];
        }
        if let Err(effects) = self.check_settlement(output, true) {
            return effects;
        }
        let Some(staged) = self.staged.take() else {
            return Vec::new();
        };
        let outputs = named_outputs(&staged.topology, &staged.awaiting);
        let persisted = persist_list(&staged.topology, &staged.touched, &BTreeSet::new());
        self.committed = staged.topology;
        self.in_flight = None;
        self.bump();
        vec![
            DisplayEffect::Persist(persisted),
            DisplayEffect::Settled {
                outputs,
                rollback: None,
            },
        ]
    }

    fn commit(&mut self, topology: DisplayTopology<P>, touched: BTreeSet<OutputId>) {
        let previous = std::mem::replace(&mut self.committed, topology);
        self.in_flight = (previous.changed_outputs(&self.committed).len() > 1)
            .then_some(InFlightCommit { previous, touched });
    }

    fn revert(&mut self, output: OutputId) -> Vec<DisplayEffect<P>> {
        match self.check_settlement(output, false) {
            Ok(()) => self.rollback(RollbackReason::UserRevert),
            Err(effects) => effects,
        }
    }

    fn rollback(&mut self, reason: RollbackReason) -> Vec<DisplayEffect<P>> {
        let Some(staged) = self.staged.take() else {
            return Vec::new();
        };
        if reason != RollbackReason::UserRevert {
            self.settled_siblings = None;
        }
        let outputs = named_outputs(&staged.topology, &staged.awaiting);
        let mut touched = staged.touched;
        touched.extend(
            self.committed
                .ensure_enabled_output(&staged.awaiting, &touched),
        );
        let diff = staged.topology.diff(&self.committed, &staged.awaiting);
        let persisted = persist_list(&self.committed, &touched, &staged.awaiting);
        self.record_rollback();
        vec![
            DisplayEffect::ApplyToBackend(diff),
            DisplayEffect::Persist(persisted),
            DisplayEffect::Settled {
                outputs,
                rollback: Some(reason),
            },
        ]
    }

    fn tick(&mut self, now: Instant) -> Vec<DisplayEffect<P>> {
        let Some(staged) = self.staged.as_mut() else {
            return Vec::new();
        };
        if staged.countdown.has_expired(now) {
            return self.rollback(RollbackReason::Timeout);
        }
        let remaining_secs = staged.countdown.remaining_secs(now);
        if remaining_secs == staged.announced_secs {
            return Vec::new();
        }
        staged.announced_secs = remaining_secs;
        let outputs = named_outputs(&staged.topology, &staged.awaiting);
        self.bump();
        vec![DisplayEffect::Countdown {
            outputs,
            remaining_secs,
        }]
    }

    fn hotplug(&mut self, disconnected: &[OutputId]) -> Vec<DisplayEffect<P>> {
        self.in_flight = None;
        self.settled_siblings = None;
        let Some(staged) = self.staged.as_mut() else {
            return Vec::new();
        };
        let outputs = named_outputs(&staged.topology, &staged.awaiting);
        for &id in disconnected {
            self.committed.disconnect(id);
            staged.topology.remove(id);
            staged.touched.remove(&id);
        }
        let mut effects = self.rollback(RollbackReason::Hotplug);
        for effect in &mut effects {
            if let DisplayEffect::Settled { outputs: out, .. } = effect {
                out.clone_from(&outputs);
            }
        }
        effects
    }

    fn apply_failed(&mut self, output: OutputId, message: String) -> Vec<DisplayEffect<P>> {
        let reason = RollbackReason::ApplyFailed { output, message };
        if self.staged.is_some() {
            return self.rollback(reason);
        }
        let Some(batch) = self.in_flight.take_if(|b| b.touched.contains(&output)) else {
            return Vec::new();
        };
        let outputs = named_outputs(&self.committed, &BTreeSet::from([output]));
        let diff = self
            .committed
            .diff(&batch.previous, &BTreeSet::from([output]));
        self.committed = batch.previous;
        let persisted = persist_list(&self.committed, &batch.touched, &BTreeSet::new());
        self.record_rollback();
        vec![
            DisplayEffect::ApplyToBackend(diff),
            DisplayEffect::Persist(persisted),
            DisplayEffect::Settled {
                outputs,
                rollback: Some(reason),
            },
        ]
    }

    fn normalize_mode(&mut self, output: OutputId, mode: DisplayMode) {
        let topology = match self.staged.as_mut() {
            Some(staged) => &mut staged.topology,
            None => &mut self.committed,
        };
        if let Some(out) = topology.get_mut(output) {
            out.mode = mode;
        }
    }

    fn observe(&mut self, live: DisplayTopology<P>) -> Vec<DisplayEffect<P>> {
        let Some(staged) = self.staged.as_mut() else {
            self.committed = live;
            return Vec::new();
        };
        let changed = staged.topology.changed_outputs(&live);
        if changed.is_empty() {
            return Vec::new();
        }
        let invalidated = changed.iter().any(|id| {
            staged.awaiting.contains(id) && live.get(*id).is_some_and(|o| !o.user_enabled || !o.hdr)
        });
        for &id in &changed {
            if let (Some(before), Some(after), Some(base)) = (
                staged.topology.get(id),
                live.get(id),
                self.committed.get_mut(id),
            ) {
                base.rebase(before, after);
            }
        }
        staged.topology = live;
        self.bump();
        if invalidated {
            return self.rollback(RollbackReason::ExternalChange);
        }
        Vec::new()
    }

    fn pause(&mut self, now: Instant) -> Vec<DisplayEffect<P>> {
        self.session_active = false;
        if let Some(staged) = self.staged.as_mut() {
            staged.countdown = staged.countdown.pause(now);
        }
        Vec::new()
    }

    fn resume(&mut self, now: Instant) -> Vec<DisplayEffect<P>> {
        if self.session_active {
            return Vec::new();
        }
        self.session_active = true;
        let Some(staged) = self.staged.as_mut() else {
            return Vec::new();
        };
        staged.countdown = staged.countdown.resume(now);
        let remaining_secs = staged.countdown.remaining_secs(now);
        staged.announced_secs = remaining_secs;
        if let Some(prompt) = staged.prompt.as_mut() {
            self.prompt_generation += 1;
            prompt.generation = self.prompt_generation;
        }
        let outputs = named_outputs(&staged.topology, &staged.awaiting);
        self.bump();
        vec![DisplayEffect::Countdown {
            outputs,
            remaining_secs,
        }]
    }
}

fn named_outputs<P: Clone + PartialEq>(
    topology: &DisplayTopology<P>,
    ids: &BTreeSet<OutputId>,
) -> Vec<(OutputId, String)> {
    ids.iter()
        .filter_map(|&id| Some((id, topology.get(id)?.name.clone())))
        .collect()
}

fn persist_list<P: Clone + PartialEq>(
    topology: &DisplayTopology<P>,
    ids: &BTreeSet<OutputId>,
    force_sdr: &BTreeSet<OutputId>,
) -> Vec<PersistedOutput<P>> {
    ids.iter()
        .filter_map(|&id| {
            let out = topology.get(id)?;
            Some(PersistedOutput {
                id,
                topology: out.clone(),
                hdr: HdrPersistence::for_output(out, force_sdr.contains(&id)),
            })
        })
        .collect()
}
