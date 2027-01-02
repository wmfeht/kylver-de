// SPDX-License-Identifier: MIT

use std::time::Instant;

use super::{DisplayEffect, DisplayTransaction};
use crate::geometry::WindowId;
use crate::output::OutputId;
use crate::power::PowerState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HdrPopoverTarget {
    pub window: Option<WindowId>,
    pub output: OutputId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrPopoverVerb {
    Open,
    Toggle,
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HdrPopoverRequest {
    pub verb: HdrPopoverVerb,
    pub window: Option<WindowId>,
    pub output_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HdrPopoverEvent {
    pub output_name: String,
    pub remaining_secs: u8,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HdrPromptStatus {
    pub output_name: String,
    pub remaining_secs: u8,
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum PopoverPhase {
    #[default]
    Idle,
    Open(HdrPopoverTarget),
    Closing,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HdrPopoverCoordinator {
    phase: PopoverPhase,
    events: Vec<HdrPopoverEvent>,
    requests: Vec<HdrPopoverRequest>,
    announced_prompt: u64,
    prompted_output: Option<OutputId>,
    notice: Option<String>,
    content_revision: u64,
    published: Option<(u64, u64)>,
}

impl HdrPopoverCoordinator {
    #[must_use]
    pub const fn target(&self) -> Option<HdrPopoverTarget> {
        match self.phase {
            PopoverPhase::Open(target) => Some(target),
            PopoverPhase::Idle | PopoverPhase::Closing => None,
        }
    }

    #[must_use]
    pub fn is_closing(&self) -> bool {
        self.phase == PopoverPhase::Closing
    }

    pub fn opened(&mut self, target: HdrPopoverTarget, transaction_revision: u64) {
        self.phase = PopoverPhase::Open(target);
        self.notice = None;
        self.published = Some((transaction_revision, self.content_revision));
    }

    pub fn closed(&mut self) {
        self.phase = PopoverPhase::Closing;
        self.notice = None;
    }

    pub fn dismissed(&mut self) {
        self.notice = None;
        if matches!(self.phase, PopoverPhase::Open(_)) {
            self.phase = PopoverPhase::Idle;
        }
    }

    pub fn shown(&mut self) {
        if self.phase == PopoverPhase::Closing {
            self.phase = PopoverPhase::Idle;
        }
        self.invalidate();
    }

    pub fn detach_window(&mut self, window: WindowId) -> bool {
        let PopoverPhase::Open(target) = &mut self.phase else {
            return false;
        };
        if target.window != Some(window) {
            return false;
        }
        target.window = None;
        self.invalidate();
        true
    }

    pub fn invalidate(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
    }

    #[must_use]
    pub fn needs_snapshot(&self, transaction_revision: u64) -> bool {
        let current = (transaction_revision, self.content_revision);
        self.published.unwrap_or((0, 0)) != current
    }

    pub fn snapshot_published(&mut self, transaction_revision: u64) {
        self.published = Some((transaction_revision, self.content_revision));
    }

    pub fn request(&mut self, request: HdrPopoverRequest) {
        self.requests.push(request);
    }

    pub fn report_error(&mut self, output_name: &str, error: &str) {
        let name = output_name.trim();
        let duplicate = self.events.last().is_some_and(|last| {
            last.remaining_secs == 0
                && last.error == error
                && if name.is_empty() {
                    !last.output_name.is_empty()
                } else {
                    last.output_name.trim() == name
                }
        });
        if !duplicate {
            self.push_error(name, error);
        }
    }

    pub fn push_error(&mut self, output_name: &str, error: &str) {
        self.events.push(HdrPopoverEvent {
            output_name: output_name.to_owned(),
            remaining_secs: 0,
            error: error.to_owned(),
        });
    }

    pub fn observe<P>(&mut self, effect: &DisplayEffect<P>) {
        match effect {
            DisplayEffect::Countdown {
                outputs,
                remaining_secs,
            } => {
                self.notice = None;
                self.push_events(outputs, *remaining_secs, "");
            }
            DisplayEffect::Settled { outputs, rollback } => {
                let notice = rollback.as_ref().and_then(|r| r.notice());
                self.notice = notice
                    .filter(|_| self.target().is_some())
                    .map(str::to_owned);
                self.push_events(outputs, 0, notice.unwrap_or_default());
            }
            DisplayEffect::ApplyToBackend(_)
            | DisplayEffect::Persist(_)
            | DisplayEffect::Rejected(_) => {}
        }
    }

    fn push_events(&mut self, outputs: &[(OutputId, String)], remaining_secs: u8, error: &str) {
        // The shell shows the most recent event, so the prompted output goes last.
        let mut ordered: Vec<&(OutputId, String)> = outputs.iter().collect();
        ordered.sort_by_key(|(id, _)| self.prompted_output == Some(*id));
        self.events
            .extend(ordered.into_iter().map(|(_, name)| HdrPopoverEvent {
                output_name: name.clone(),
                remaining_secs,
                error: error.to_owned(),
            }));
    }

    pub fn sync_prompt<P: Clone + PartialEq>(
        &mut self,
        transaction: &DisplayTransaction<P>,
        power: &PowerState,
    ) {
        let Some(staged) = transaction.staged() else {
            self.prompted_output = None;
            return;
        };
        let (Some(prompt), Some(target)) = (staged.prompt, transaction.prompt_target(power)) else {
            return;
        };
        let retarget = self
            .prompted_output
            .is_some_and(|id| !staged.awaiting.contains(&id));
        if prompt.generation == self.announced_prompt && !retarget {
            return;
        }
        if !transaction.is_session_active() {
            return;
        }
        self.announced_prompt = prompt.generation;
        self.prompted_output = Some(target);
        if let Some(out) = staged.topology.get(target) {
            self.move_event_last(&out.name);
            self.requests.push(HdrPopoverRequest {
                verb: HdrPopoverVerb::Open,
                window: None,
                output_name: out.name.clone(),
            });
        }
    }

    fn move_event_last(&mut self, name: &str) {
        if let Some(idx) = self
            .events
            .iter()
            .rposition(|e| e.output_name == name && e.remaining_secs > 0)
        {
            let event = self.events.remove(idx);
            self.events.push(event);
        }
    }

    pub fn take_events(&mut self) -> Vec<HdrPopoverEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn take_requests(&mut self) -> Vec<HdrPopoverRequest> {
        std::mem::take(&mut self.requests)
    }

    #[must_use]
    pub fn status<P: Clone + PartialEq>(
        &self,
        transaction: &DisplayTransaction<P>,
        output: OutputId,
        now: Instant,
    ) -> Option<HdrPromptStatus> {
        let Some(staged) = transaction.staged() else {
            let notice = self.notice.clone()?;
            return Some(HdrPromptStatus {
                output_name: transaction.committed().get(output)?.name.clone(),
                remaining_secs: 0,
                notice: Some(notice),
            });
        };
        let shown = if staged.awaiting.contains(&output) {
            output
        } else {
            *staged.awaiting.first()?
        };
        Some(HdrPromptStatus {
            output_name: staged.topology.get(shown)?.name.clone(),
            remaining_secs: staged.countdown.remaining_secs(now),
            notice: None,
        })
    }
}

impl HdrPopoverVerb {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Toggle => "toggle",
            Self::Close => "close",
        }
    }
}
