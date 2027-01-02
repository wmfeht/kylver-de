// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::time::Instant;

use super::{
    ConfirmationCountdown, DisplayEffect, DisplayTopology, DisplayTransaction, OutputTopology,
    PromptRequest, StagedDisplay, named_outputs, persist_list,
};
use crate::output::OutputId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrPersistence {
    Save(bool),
    KeepSaved,
}

impl HdrPersistence {
    pub(super) fn for_output<P>(out: &OutputTopology<P>, force_sdr: bool) -> Self {
        if force_sdr {
            Self::Save(false)
        } else if out.user_enabled {
            Self::Save(out.hdr)
        } else {
            Self::KeepSaved
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayEdit {
    pub output: OutputId,
    pub hdr: Option<bool>,
    pub confirm: bool,
    pub suppress_prompt: bool,
}

impl DisplayEdit {
    #[must_use]
    pub const fn implicit(output: OutputId) -> Self {
        Self {
            output,
            hdr: None,
            confirm: false,
            suppress_prompt: true,
        }
    }

    fn arms<P>(&self, before: &OutputTopology<P>, after: &OutputTopology<P>) -> bool {
        !before.hdr && after.hdr && !self.confirm
    }

    fn releases<P>(&self, after: &OutputTopology<P>) -> bool {
        !after.hdr || !after.user_enabled || self.confirm
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayApply<P> {
    pub candidate: DisplayTopology<P>,
    pub edits: Vec<DisplayEdit>,
    pub now: Instant,
}

#[derive(Default)]
struct ApplyPlan {
    touched: BTreeSet<OutputId>,
    awaiting: BTreeSet<OutputId>,
    armed: BTreeSet<OutputId>,
    released: BTreeSet<OutputId>,
    force_sdr: BTreeSet<OutputId>,
    prompt: Option<OutputId>,
}

impl ApplyPlan {
    fn record<P>(
        &mut self,
        edit: &DisplayEdit,
        before: &OutputTopology<P>,
        after: &OutputTopology<P>,
    ) {
        let id = edit.output;
        self.touched.insert(id);
        if edit.hdr == Some(false) {
            self.force_sdr.insert(id);
        }
        if edit.arms(before, after) {
            self.awaiting.insert(id);
            self.armed.insert(id);
            if !edit.suppress_prompt && self.prompt.is_none() {
                self.prompt = Some(id);
            }
        } else if edit.releases(after) && self.awaiting.remove(&id) {
            self.released.insert(id);
            if !after.hdr {
                self.force_sdr.insert(id);
            }
        }
    }
}

impl<P: Clone + PartialEq> DisplayTransaction<P> {
    pub(super) fn apply(&mut self, apply: DisplayApply<P>) -> Vec<DisplayEffect<P>> {
        let mut plan = self.plan(&apply);
        let before = self.effective().clone();
        plan.touched
            .extend(before.changed_outputs(&apply.candidate));
        let diff = before.diff(&apply.candidate, &plan.touched);
        let mut effects = vec![DisplayEffect::ApplyToBackend(diff)];
        if !plan.released.is_empty() {
            effects.push(DisplayEffect::Settled {
                outputs: named_outputs(&apply.candidate, &plan.released),
                rollback: None,
            });
        }
        self.settled_siblings = None;
        self.in_flight = None;
        self.bump();
        if plan.awaiting.is_empty() {
            effects.push(self.commit_now(apply.candidate, &plan));
        } else {
            effects.extend(self.stage(apply, plan));
        }
        effects
    }

    fn plan(&self, apply: &DisplayApply<P>) -> ApplyPlan {
        let before = self.effective();
        let mut plan = ApplyPlan {
            awaiting: self
                .staged
                .as_ref()
                .map(|s| s.awaiting.clone())
                .unwrap_or_default(),
            ..ApplyPlan::default()
        };
        for edit in &apply.edits {
            if let (Some(prev), Some(next)) =
                (before.get(edit.output), apply.candidate.get(edit.output))
            {
                plan.record(edit, prev, next);
            }
        }
        plan
    }

    fn commit_now(&mut self, candidate: DisplayTopology<P>, plan: &ApplyPlan) -> DisplayEffect<P> {
        let mut touched = plan.touched.clone();
        if let Some(staged) = self.staged.take() {
            touched.extend(staged.touched);
        }
        let persisted = persist_list(&candidate, &touched, &plan.force_sdr);
        self.commit(candidate, touched);
        DisplayEffect::Persist(persisted)
    }

    fn stage(&mut self, apply: DisplayApply<P>, plan: ApplyPlan) -> Vec<DisplayEffect<P>> {
        let mut force_sdr = plan.force_sdr;
        force_sdr.extend(plan.awaiting.iter().copied());
        let persisted = persist_list(&self.committed, &plan.touched, &force_sdr);
        let fresh = ConfirmationCountdown::start(apply.now, self.session_active);
        let prompt = plan.prompt.map(|preferred| {
            self.prompt_generation += 1;
            PromptRequest {
                generation: self.prompt_generation,
                preferred,
            }
        });
        let mut staged = self.staged.take().unwrap_or_else(|| StagedDisplay {
            topology: DisplayTopology::default(),
            countdown: fresh,
            awaiting: BTreeSet::new(),
            touched: BTreeSet::new(),
            prompt: None,
            announced_secs: fresh.remaining_secs(apply.now),
        });
        staged.topology = apply.candidate;
        staged.awaiting = plan.awaiting;
        staged.touched.extend(plan.touched);
        staged.prompt = prompt.or(staged.prompt);
        let mut effects = vec![DisplayEffect::Persist(persisted)];
        if !plan.armed.is_empty() {
            staged.countdown = fresh;
        }
        if !plan.armed.is_empty() || !plan.released.is_empty() {
            staged.announced_secs = staged.countdown.remaining_secs(apply.now);
            effects.push(DisplayEffect::Countdown {
                outputs: named_outputs(&staged.topology, &staged.awaiting),
                remaining_secs: staged.announced_secs,
            });
        }
        self.staged = Some(staged);
        effects
    }
}
