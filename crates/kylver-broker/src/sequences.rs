// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_protocol::automation::command::{
    Act, Action, After, Desired, Event as InputEvent, Input, KeyAction, Modifier, Mutation,
    Recipient, Route, ScrollPx, Sequence, Step,
};
use kylver_protocol::automation::{
    Capability, ErrorCode, Isolation, Limits, ObservationPhase, Operation, Reply, Status, TargetRef,
};
use serde_json::{Map, Value, json};

use crate::grants::{Access, Caller, Grants, Permit, Revocation, Target};
use crate::mutations::{
    self, History, Lookup, MutationKey, ObservationPlan, ObservationRequest, Plan,
};

#[cfg(test)]
mod tests;

pub const DEFAULT_MAX_SEQUENCE_EVENTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SequenceLimits {
    pub base: Limits,
    pub max_events: usize,
}

impl Default for SequenceLimits {
    fn default() -> Self {
        Self {
            base: Limits::default(),
            max_events: DEFAULT_MAX_SEQUENCE_EVENTS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterruptionTrigger {
    StopBadgeClick,
    StopChord,
    Lock,
    Disconnect,
    ProcessDeath,
    Expiry,
}

impl InterruptionTrigger {
    pub const fn code(self) -> ErrorCode {
        match self {
            Self::StopBadgeClick | Self::StopChord => ErrorCode::Interrupted,
            Self::Lock => ErrorCode::SessionLocked,
            Self::Disconnect | Self::ProcessDeath => ErrorCode::Revoked,
            Self::Expiry => ErrorCode::Timeout,
        }
    }

    pub const fn revocation(self) -> Revocation {
        match self {
            Self::StopBadgeClick | Self::StopChord => Revocation::Stop,
            Self::Lock => Revocation::Lock,
            Self::Disconnect | Self::ProcessDeath => Revocation::Disconnect,
            Self::Expiry => Revocation::Timeout,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StopBadgeClick => "stop_badge_click",
            Self::StopChord => "stop_chord",
            Self::Lock => "lock",
            Self::Disconnect => "disconnect",
            Self::ProcessDeath => "process_death",
            Self::Expiry => "expiry",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityEvent {
    Interruption(InterruptionTrigger),
    // Physical pointer jitter and unrelated user input must not abort an active sequence.
    PhysicalPointerMotion { dx: i32, dy: i32 },
    UnrelatedUserInput,
}

impl ActivityEvent {
    pub const fn interruption(self) -> Option<InterruptionTrigger> {
        match self {
            Self::Interruption(trigger) => Some(trigger),
            Self::PhysicalPointerMotion { .. } | Self::UnrelatedUserInput => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeldInput {
    Key(String),
    Modifier(Modifier),
    Button(u32),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeldInputs {
    stack: Vec<HeldInput>,
}

impl HeldInputs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub fn len(&self) -> usize {
        self.stack.len()
    }

    pub fn as_slice(&self) -> &[HeldInput] {
        &self.stack
    }

    fn push_unique(&mut self, item: HeldInput) {
        if !self.stack.contains(&item) {
            self.stack.push(item);
        }
    }

    fn remove_item(&mut self, item: &HeldInput) {
        if let Some(pos) = self.stack.iter().rposition(|held| held == item) {
            self.stack.remove(pos);
        }
    }

    pub fn record_before(&mut self, event: &InputEvent) {
        match event {
            InputEvent::Down { down } => self.push_unique(HeldInput::Button(*down)),
            InputEvent::Key {
                key,
                mods,
                action: Some(KeyAction::Down),
            } => {
                for modifier in mods {
                    self.push_unique(HeldInput::Modifier(*modifier));
                }
                self.push_unique(HeldInput::Key(key.clone()));
            }
            _ => {}
        }
    }

    pub fn record_after(&mut self, event: &InputEvent) {
        match event {
            InputEvent::Up { up } => self.remove_item(&HeldInput::Button(*up)),
            InputEvent::Key {
                key,
                mods,
                action: Some(KeyAction::Up),
            } => {
                self.remove_item(&HeldInput::Key(key.clone()));
                for modifier in mods.iter().rev() {
                    self.remove_item(&HeldInput::Modifier(*modifier));
                }
            }
            _ => {}
        }
    }

    pub fn release_all(&mut self, release: &mut impl FnMut(&HeldInput) -> bool) -> Vec<HeldInput> {
        let mut released = Vec::with_capacity(self.stack.len());
        let mut stuck = Vec::new();
        while let Some(item) = self.stack.pop() {
            if release(&item) {
                released.push(item);
            } else {
                stuck.push(item);
            }
        }
        stuck.reverse();
        self.stack = stuck;
        released
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardState {
    pub now: Instant,
    pub focused_window: Option<String>,
    pub output_id: u64,
    pub output_epoch: u64,
    pub structural_revision: u64,
    pub blocking_modal: Option<String>,
    pub modal_parent: Option<String>,
    pub activities: Vec<ActivityEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepBinding {
    pub target: Target,
    pub generation: u64,
    pub revision: u64,
    pub window: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub enum DispatchedEvent<'a> {
    Act(&'a Act),
    Input(&'a InputEvent),
}

pub struct SequenceRequest<'a> {
    pub mutation_key: MutationKey<'a>,
    pub mutation: &'a Mutation<Sequence>,
    pub session_dry_run: bool,
    pub limits: SequenceLimits,
    pub session_deadline: Instant,
    pub observe_target: Option<(Target, u64)>,
}

pub struct SequenceContext<'a> {
    pub grants: &'a mut Grants,
    pub caller: &'a Caller,
    pub history: &'a mut History,
    pub now: Instant,
}

pub struct DispatchItem<'a> {
    pub step_index: usize,
    pub event_index: usize,
    pub event: DispatchedEvent<'a>,
    pub binding: &'a StepBinding,
}

pub trait SequenceHost {
    fn resolve_step(&mut self, index: usize, step: &Step) -> Result<StepBinding, ErrorCode>;
    fn sample_guard(&mut self) -> GuardState;
    fn dispatch_event(&mut self, item: DispatchItem<'_>) -> Result<(), InterruptionTrigger>;
    fn release_input(&mut self, input: &HeldInput) -> bool;
    fn observe(&mut self, plan: &ObservationPlan) -> Result<Value, ErrorCode>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopReason {
    Trigger(InterruptionTrigger),
    Guard {
        code: ErrorCode,
        reason: &'static str,
    },
}

impl StopReason {
    const fn code(self) -> ErrorCode {
        match self {
            Self::Trigger(trigger) => trigger.code(),
            Self::Guard { code, .. } => code,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Trigger(trigger) => trigger.as_str(),
            Self::Guard { reason, .. } => reason,
        }
    }

    const fn revocation(self) -> Option<Revocation> {
        match self {
            Self::Trigger(trigger) => Some(trigger.revocation()),
            Self::Guard { .. } => None,
        }
    }
}

struct PreparedStep {
    access: Access,
    binding: StepBinding,
}

struct Preflight {
    steps: Vec<PreparedStep>,
    distinct_access: Vec<Access>,
    observation: Option<ObservationPlan>,
    sequence_deadline: Instant,
    total_events: usize,
    dry_run: bool,
}

struct ExecutionProgress {
    completed_steps: usize,
    partial_events: usize,
    held: HeldInputs,
}

impl ExecutionProgress {
    fn new() -> Self {
        Self {
            completed_steps: 0,
            partial_events: 0,
            held: HeldInputs::new(),
        }
    }
}

struct ExecutionOutcome {
    completed_steps: usize,
    partial_events: usize,
    total_events: usize,
    released_inputs: usize,
    stuck_inputs: usize,
    stop: Option<StopReason>,
}

struct RunContext<'a> {
    grants: &'a Grants,
    deadline: Instant,
    permits: &'a [(Access, Permit)],
    baseline: &'a GuardState,
    seq_window: Option<&'a str>,
}

struct StepTarget<'a> {
    expect_focus: Option<&'a str>,
    active_window: Option<&'a str>,
}

struct PendingObservation<'a> {
    plan: &'a ObservationPlan,
    permit: Option<Permit>,
    now: Instant,
}

pub fn execute_sequence(
    ctx: &mut SequenceContext<'_>,
    req: &SequenceRequest<'_>,
    host: &mut impl SequenceHost,
) -> Result<Reply, ErrorCode> {
    if let Some(cached) = check_history(ctx, req)? {
        return Ok(cached);
    }
    let preflight = preflight_sequence(ctx, req, host)?;
    let plan = build_plan(req, &preflight);
    if preflight.dry_run {
        return run_dry(ctx, req, &plan, host);
    }
    run_live(ctx, req, (&preflight, &plan), host)
}

fn check_history(
    ctx: &mut SequenceContext<'_>,
    req: &SequenceRequest<'_>,
) -> Result<Option<Reply>, ErrorCode> {
    let alive = ctx.now < req.session_deadline && ctx.grants.revocation().is_none();
    let recorded = ctx.history.auth_tag(req.mutation_key.request_id);
    let epoch = ctx.grants.invalidation_epoch();
    match ctx.history.check(&req.mutation_key, alive, || {
        ctx.grants.check_caller(ctx.caller, ctx.now)?;
        if recorded.is_some_and(|tag| tag != epoch) {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    })? {
        Lookup::Replay(reply) => Ok(Some(reply)),
        Lookup::InFlight => Ok(Some(mutations::in_flight_reply(
            Value::Null,
            req.mutation_key.request_id,
        ))),
        Lookup::Unknown(reason) => Ok(Some(mutations::unknown_reply(
            Value::Null,
            req.mutation_key.request_id,
            reason,
        ))),
        Lookup::New => Ok(None),
    }
}

fn build_plan(req: &SequenceRequest<'_>, preflight: &Preflight) -> Plan {
    Plan {
        op: Operation::Sequence,
        request_id: req.mutation_key.request_id.to_owned(),
        dry_run: preflight.dry_run,
        target_ref: req.mutation.operation.window.clone(),
        pending_dependent_checks: (1..req.mutation.operation.steps.len()).collect(),
        observation: preflight.observation.clone(),
    }
}

fn reserve_history(ctx: &mut SequenceContext<'_>, key: &MutationKey<'_>) -> Result<(), ErrorCode> {
    ctx.history.reserve(key)?;
    ctx.history
        .set_auth_tag(key.request_id, ctx.grants.invalidation_epoch());
    Ok(())
}

fn run_dry(
    ctx: &mut SequenceContext<'_>,
    req: &SequenceRequest<'_>,
    plan: &Plan,
    host: &mut impl SequenceHost,
) -> Result<Reply, ErrorCode> {
    reserve_history(ctx, &req.mutation_key)?;
    let mut reply = mutations::rehearsed_reply(Value::Null, plan);
    if let Some(obs_plan) = &plan.observation {
        mutations::attach_observation(
            &mut reply,
            ObservationPhase::Current,
            host.observe(obs_plan),
        );
    }
    ctx.history.finish(&plan.request_id, reply.clone())?;
    Ok(reply)
}

fn run_live(
    ctx: &mut SequenceContext<'_>,
    req: &SequenceRequest<'_>,
    (preflight, plan): (&Preflight, &Plan),
    host: &mut impl SequenceHost,
) -> Result<Reply, ErrorCode> {
    let step_permits = acquire_step_permits(ctx, &preflight.distinct_access)?;
    let obs_permit = acquire_obs_permit(ctx, preflight.observation.as_ref())?;
    reserve_history(ctx, &req.mutation_key)?;

    let baseline = host.sample_guard();
    let mut progress = ExecutionProgress::new();
    let run_ctx = RunContext {
        grants: ctx.grants,
        deadline: preflight.sequence_deadline,
        permits: &step_permits,
        baseline: &baseline,
        seq_window: req.mutation.operation.window.as_deref(),
    };
    let stop = run_steps(&run_ctx, req.mutation, preflight, (&mut progress, host));
    let released = progress
        .held
        .release_all(&mut |item| host.release_input(item));
    apply_stop_revocation(ctx.grants, stop);

    let outcome = ExecutionOutcome {
        completed_steps: progress.completed_steps,
        partial_events: progress.partial_events,
        total_events: preflight.total_events,
        released_inputs: released.len(),
        stuck_inputs: progress.held.len(),
        stop,
    };
    let mut reply = build_reply(plan, &outcome);
    let obs_now = attach_final_observation(ctx, (plan, obs_permit), host, &mut reply);
    if stop.is_none() && ctx.grants.revocation().is_none() {
        let finish_now = obs_now.unwrap_or_else(|| host.sample_guard().now);
        finish_step_permits(ctx, step_permits, finish_now);
    }
    ctx.history.finish(&plan.request_id, reply.clone())?;
    Ok(reply)
}

fn apply_stop_revocation(grants: &mut Grants, stop: Option<StopReason>) {
    if let Some(revocation) = stop.and_then(StopReason::revocation) {
        grants.revoke(revocation);
    }
}

fn finish_step_permits(
    ctx: &mut SequenceContext<'_>,
    step_permits: Vec<(Access, Permit)>,
    finish_now: Instant,
) {
    for (access, permit) in step_permits {
        let _ = ctx.grants.finish(ctx.caller, &access, permit, finish_now);
    }
}

fn attach_final_observation(
    ctx: &mut SequenceContext<'_>,
    (plan, obs_permit): (&Plan, Option<Permit>),
    host: &mut impl SequenceHost,
    reply: &mut Reply,
) -> Option<Instant> {
    let obs_plan = plan.observation.as_ref()?;
    let sample = host.sample_guard();
    if let Some(trigger) = sample.activities.iter().find_map(|e| e.interruption()) {
        apply_stop_revocation(ctx.grants, Some(StopReason::Trigger(trigger)));
        mutations::attach_observation(reply, ObservationPhase::After, Err(ErrorCode::Revoked));
        return Some(sample.now);
    }
    let pending = PendingObservation {
        plan: obs_plan,
        permit: obs_permit,
        now: sample.now,
    };
    let result = finish_observation(ctx, pending, host);
    mutations::attach_observation(reply, ObservationPhase::After, result);
    Some(sample.now)
}

fn preflight_sequence(
    ctx: &mut SequenceContext<'_>,
    req: &SequenceRequest<'_>,
    host: &mut impl SequenceHost,
) -> Result<Preflight, ErrorCode> {
    if ctx.now >= req.session_deadline || ctx.grants.revocation().is_some() {
        return Err(ErrorCode::Revoked);
    }
    let mutation = req.mutation;
    validate_header(mutation)?;
    let total_events = validate_limits(&mutation.operation, mutation.timeout_ms, req.limits)?;
    let timeout_ms = mutation
        .timeout_ms
        .unwrap_or(req.limits.base.max_sequence_ms);
    let sequence_deadline = req.session_deadline.min(
        ctx.now
            .checked_add(Duration::from_millis(timeout_ms))
            .ok_or(ErrorCode::InvalidArgument)?,
    );

    let (steps, distinct_access) = validate_all_steps(ctx, &mutation.operation.steps, host)?;
    let observation = preflight_obs(ctx, mutation, &steps, req.observe_target.as_ref())?;
    Ok(Preflight {
        steps,
        distinct_access,
        observation,
        sequence_deadline,
        total_events,
        dry_run: mutations::effective_dry_run(req.session_dry_run, mutation.dry_run),
    })
}

fn validate_header(mutation: &Mutation<Sequence>) -> Result<(), ErrorCode> {
    let window_ok = mutation.operation.window.as_deref().is_none_or(valid_id);
    (valid_id(&mutation.request_id) && window_ok)
        .then_some(())
        .ok_or(ErrorCode::InvalidArgument)
}

fn validate_all_steps(
    ctx: &mut SequenceContext<'_>,
    raw_steps: &[Step],
    host: &mut impl SequenceHost,
) -> Result<(Vec<PreparedStep>, Vec<Access>), ErrorCode> {
    let mut steps = Vec::with_capacity(raw_steps.len());
    let mut distinct_access = Vec::new();
    for (index, step) in raw_steps.iter().enumerate() {
        let prepared = validate_step(ctx, index, step, host)?;
        if !distinct_access.contains(&prepared.access) {
            distinct_access.push(prepared.access.clone());
        }
        steps.push(prepared);
    }
    Ok((steps, distinct_access))
}

fn limits_positive(limits: SequenceLimits) -> bool {
    limits.base.max_sequence_steps != 0
        && limits.base.max_sequence_ms != 0
        && limits.max_events != 0
}

fn count_sequence_events(sequence: &Sequence, max_events: usize) -> Result<usize, ErrorCode> {
    let mut total = 0usize;
    for step in &sequence.steps {
        let count = step_event_count(step)?;
        total = total.checked_add(count).ok_or(ErrorCode::InvalidArgument)?;
        if total > max_events {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    Ok(total)
}

fn step_event_count(step: &Step) -> Result<usize, ErrorCode> {
    match step {
        Step::UiAct(_) => Ok(1),
        Step::InputPerform(input) if !input.events.is_empty() => Ok(input.events.len()),
        Step::InputPerform(_) => Err(ErrorCode::InvalidArgument),
    }
}

fn validate_limits(
    sequence: &Sequence,
    timeout_ms: Option<u64>,
    limits: SequenceLimits,
) -> Result<usize, ErrorCode> {
    if !limits_positive(limits) {
        return Err(ErrorCode::InvalidArgument);
    }
    let steps_ok = (1..=limits.base.max_sequence_steps).contains(&sequence.steps.len());
    let timeout_ok = timeout_ms.is_none_or(|ms| (1..=limits.base.max_sequence_ms).contains(&ms));
    if !steps_ok || !timeout_ok {
        return Err(ErrorCode::InvalidArgument);
    }
    count_sequence_events(sequence, limits.max_events)
}

fn validate_step(
    ctx: &mut SequenceContext<'_>,
    index: usize,
    step: &Step,
    host: &mut impl SequenceHost,
) -> Result<PreparedStep, ErrorCode> {
    let (capability, expected_revision) = match step {
        Step::UiAct(act) => {
            validate_act(act)?;
            let cap = if act.action == Action::SetMuted {
                Capability::AudioSetMuted
            } else {
                Capability::SemanticAct
            };
            (cap, act.expected_revision)
        }
        Step::InputPerform(input) => {
            validate_input(input)?;
            if ctx.caller.isolation != Isolation::Sandboxed {
                return Err(ErrorCode::Denied);
            }
            (Capability::ForegroundInput, input.expected_revision)
        }
    };
    let binding = host.resolve_step(index, step)?;
    if expected_revision.is_some_and(|expected| binding.revision != expected) {
        return Err(ErrorCode::StaleTarget);
    }
    let access = Access {
        capability,
        target: binding.target.clone(),
        generation: binding.generation,
    };
    ctx.grants.has_active(ctx.caller, &access, ctx.now)?;
    Ok(PreparedStep { access, binding })
}

fn validate_act(act: &Act) -> Result<(), ErrorCode> {
    if !valid_target_ref(&act.target) {
        return Err(ErrorCode::InvalidArgument);
    }
    if act.action != Action::SetMuted && act.preconditions.is_some() {
        return Err(ErrorCode::InvalidArgument);
    }
    let value_ok = match act.action {
        Action::SetMuted | Action::SetChecked => matches!(act.value, Some(Desired::Toggle(_))),
        Action::SetValue => matches!(act.value, Some(Desired::Number(_))),
        _ => act.value.is_none(),
    };
    value_ok.then_some(()).ok_or(ErrorCode::InvalidArgument)
}

fn validate_input(input: &Input) -> Result<(), ErrorCode> {
    if input.route == Some(Route::Compositor) {
        return Err(ErrorCode::Unsupported);
    }
    if input.expect_focus.as_deref().is_some_and(|f| !valid_id(f)) || input.events.is_empty() {
        return Err(ErrorCode::InvalidArgument);
    }
    validate_live_events(&input.events)?;
    validate_recipient(input)
}

fn validate_live_events(events: &[InputEvent]) -> Result<(), ErrorCode> {
    for event in events {
        validate_input_event(event)?;
        if is_unsupported_live_event(event) {
            return Err(ErrorCode::Unsupported);
        }
    }
    Ok(())
}

fn is_unsupported_live_event(event: &InputEvent) -> bool {
    is_mark_only(event) || (is_pixel(event) && !matches!(event, InputEvent::ClickPx { .. }))
}

fn validate_recipient(input: &Input) -> Result<(), ErrorCode> {
    let ok = match &input.recipient {
        Recipient::Control(target) => {
            valid_target_ref(target) && !input.events.iter().any(is_pixel)
        }
        Recipient::Image { capture } => valid_id(capture) && input.events.iter().all(is_pixel),
    };
    ok.then_some(()).ok_or(ErrorCode::InvalidArgument)
}

fn validate_input_event(event: &InputEvent) -> Result<(), ErrorCode> {
    let ok = match event {
        InputEvent::Click { click } => *click,
        InputEvent::Hover { hover } => *hover,
        InputEvent::SecondaryClick { secondary_click } => *secondary_click,
        InputEvent::DoubleClick { double_click } => *double_click,
        InputEvent::ScrollPx { scroll_px } => ScrollPx::valid_steps(scroll_px.steps),
        InputEvent::DragPx {
            drag_px: [start, end],
        } => start != end,
        InputEvent::Key { key, mods, .. } => valid_key_event(key, mods),
        InputEvent::Text { text } => !text.is_empty() && !text.contains('\0'),
        InputEvent::Down { down } => *down != 0,
        InputEvent::Up { up } => *up != 0,
        _ => true,
    };
    ok.then_some(()).ok_or(ErrorCode::InvalidArgument)
}

fn valid_key_event(key: &str, mods: &[Modifier]) -> bool {
    valid_id(key) && mods.len() <= 4 && mods.iter().enumerate().all(|(i, m)| !mods[..i].contains(m))
}

fn is_pixel(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::ClickPx { .. }
            | InputEvent::HoverPx { .. }
            | InputEvent::SecondaryClickPx { .. }
            | InputEvent::DoubleClickPx { .. }
            | InputEvent::ScrollPx { .. }
            | InputEvent::DragPx { .. }
    )
}

fn is_mark_only(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::Hover { .. }
            | InputEvent::SecondaryClick { .. }
            | InputEvent::DoubleClick { .. }
    )
}

fn valid_target_ref(target: &TargetRef) -> bool {
    match target {
        TargetRef::Bound { target } => valid_id(target),
        TargetRef::Mark { capture, .. } => valid_id(capture),
    }
}

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
}

fn preflight_obs(
    ctx: &mut SequenceContext<'_>,
    mutation: &Mutation<Sequence>,
    steps: &[PreparedStep],
    observe_target: Option<&(Target, u64)>,
) -> Result<Option<ObservationPlan>, ErrorCode> {
    if mutation.observe_after == After::None {
        return Ok(None);
    }
    let last = steps.last().ok_or(ErrorCode::InvalidArgument)?;
    let (target, generation) = match observe_target {
        Some((target, generation)) => (target.clone(), *generation),
        None => (last.binding.target.clone(), last.binding.generation),
    };
    mutations::preflight_observation(
        ObservationRequest {
            after: mutation.observe_after,
            mutation_capability: last.access.capability,
            target,
            generation,
        },
        |access| ctx.grants.has_active(ctx.caller, access, ctx.now),
    )
}

fn acquire_step_permits(
    ctx: &mut SequenceContext<'_>,
    accesses: &[Access],
) -> Result<Vec<(Access, Permit)>, ErrorCode> {
    let mut permits = Vec::with_capacity(accesses.len());
    for access in accesses {
        let permit = ctx.grants.acquire(ctx.caller, access, ctx.now)?;
        permits.push((access.clone(), permit));
    }
    Ok(permits)
}

fn acquire_obs_permit(
    ctx: &mut SequenceContext<'_>,
    plan: Option<&ObservationPlan>,
) -> Result<Option<Permit>, ErrorCode> {
    let Some(obs_plan) = plan else {
        return Ok(None);
    };
    ctx.grants
        .acquire(ctx.caller, &obs_plan.access, ctx.now)
        .map(Some)
}

fn run_steps(
    run_ctx: &RunContext<'_>,
    mutation: &Mutation<Sequence>,
    preflight: &Preflight,
    (progress, host): (&mut ExecutionProgress, &mut impl SequenceHost),
) -> Option<StopReason> {
    for (step_idx, step) in mutation.operation.steps.iter().enumerate() {
        let prepared = &preflight.steps[step_idx];
        let step_result = match step {
            Step::UiAct(act) => run_act_step(run_ctx, (step_idx, act, prepared), progress, host),
            Step::InputPerform(input) => {
                run_input_step(run_ctx, (step_idx, input, prepared), progress, host)
            }
        };
        if step_result.is_some() {
            return step_result;
        }
        progress.completed_steps += 1;
    }
    None
}

fn run_act_step(
    run_ctx: &RunContext<'_>,
    (step_idx, act, prepared): (usize, &Act, &PreparedStep),
    progress: &mut ExecutionProgress,
    host: &mut impl SequenceHost,
) -> Option<StopReason> {
    let state = host.sample_guard();
    let target = StepTarget {
        expect_focus: None,
        active_window: prepared.binding.window.as_deref(),
    };
    if let Some(reason) = check_event_guard(run_ctx, &state, &target) {
        return Some(reason);
    }
    if let Err(trigger) = host.dispatch_event(DispatchItem {
        step_index: step_idx,
        event_index: 0,
        event: DispatchedEvent::Act(act),
        binding: &prepared.binding,
    }) {
        return Some(StopReason::Trigger(trigger));
    }
    progress.partial_events += 1;
    None
}

fn run_input_step(
    run_ctx: &RunContext<'_>,
    (step_idx, input, prepared): (usize, &Input, &PreparedStep),
    progress: &mut ExecutionProgress,
    host: &mut impl SequenceHost,
) -> Option<StopReason> {
    let target = StepTarget {
        expect_focus: input.expect_focus.as_deref(),
        active_window: prepared.binding.window.as_deref(),
    };
    for (event_idx, event) in input.events.iter().enumerate() {
        let state = host.sample_guard();
        if let Some(reason) = check_event_guard(run_ctx, &state, &target) {
            return Some(reason);
        }
        progress.held.record_before(event);
        if let Err(trigger) = host.dispatch_event(DispatchItem {
            step_index: step_idx,
            event_index: event_idx,
            event: DispatchedEvent::Input(event),
            binding: &prepared.binding,
        }) {
            return Some(StopReason::Trigger(trigger));
        }
        progress.held.record_after(event);
        progress.partial_events += 1;
    }
    None
}

fn check_event_guard(
    run_ctx: &RunContext<'_>,
    state: &GuardState,
    target: &StepTarget<'_>,
) -> Option<StopReason> {
    if let Some(trigger) = state.activities.iter().find_map(|e| e.interruption()) {
        return Some(StopReason::Trigger(trigger));
    }
    check_revocation_or_deadline(run_ctx.grants, run_ctx.permits, run_ctx.deadline, state.now)
        .or_else(|| check_topology(run_ctx.baseline, state))
        .or_else(|| check_focus(run_ctx, state, target))
        .or_else(|| check_modal(state, run_ctx.seq_window, target.active_window))
}

fn check_topology(baseline: &GuardState, state: &GuardState) -> Option<StopReason> {
    if state.output_id != baseline.output_id || state.output_epoch != baseline.output_epoch {
        return Some(StopReason::Guard {
            code: ErrorCode::StaleFrame,
            reason: "output_epoch_changed",
        });
    }
    if state.structural_revision != baseline.structural_revision {
        return Some(StopReason::Guard {
            code: ErrorCode::StaleFrame,
            reason: "structural_revision_changed",
        });
    }
    None
}

fn check_focus(
    run_ctx: &RunContext<'_>,
    state: &GuardState,
    target: &StepTarget<'_>,
) -> Option<StopReason> {
    let expected = target
        .expect_focus
        .or(run_ctx.seq_window)
        .or(run_ctx.baseline.focused_window.as_deref())?;
    (state.focused_window.as_deref() != Some(expected)).then_some(StopReason::Guard {
        code: ErrorCode::Blocked,
        reason: "focus_changed",
    })
}

fn check_modal(
    state: &GuardState,
    seq_window: Option<&str>,
    active_window: Option<&str>,
) -> Option<StopReason> {
    let modal = state.blocking_modal.as_deref()?;
    let parent_blocked = state
        .modal_parent
        .as_deref()
        .is_some_and(|parent| active_window == Some(parent) || seq_window == Some(parent));
    if parent_blocked || active_window != Some(modal) {
        return Some(StopReason::Guard {
            code: ErrorCode::Blocked,
            reason: "blocking_modal",
        });
    }
    None
}

fn check_revocation_or_deadline(
    grants: &Grants,
    permits: &[(Access, Permit)],
    deadline: Instant,
    now: Instant,
) -> Option<StopReason> {
    if let Some(revocation) = grants.revocation() {
        return Some(stop_for_revocation(revocation));
    }
    let expired = now >= deadline || permits.iter().any(|(_, p)| p.cancellation().cancelled(now));
    expired.then_some(StopReason::Trigger(InterruptionTrigger::Expiry))
}

fn stop_for_revocation(revocation: Revocation) -> StopReason {
    match revocation {
        Revocation::Stop => StopReason::Trigger(InterruptionTrigger::StopBadgeClick),
        Revocation::Lock => StopReason::Trigger(InterruptionTrigger::Lock),
        Revocation::Disconnect => StopReason::Trigger(InterruptionTrigger::Disconnect),
        Revocation::Timeout => StopReason::Trigger(InterruptionTrigger::Expiry),
        Revocation::Restart | Revocation::Denied => StopReason::Guard {
            code: ErrorCode::Revoked,
            reason: "grant_revoked",
        },
    }
}

fn finish_observation(
    ctx: &mut SequenceContext<'_>,
    pending: PendingObservation<'_>,
    host: &mut impl SequenceHost,
) -> Result<Value, ErrorCode> {
    let permit = pending.permit.ok_or(ErrorCode::Denied)?;
    if ctx.grants.revocation().is_some() || permit.cancellation().cancelled(pending.now) {
        return Err(ErrorCode::Revoked);
    }
    ctx.grants
        .finish(ctx.caller, &pending.plan.access, permit, pending.now)?;
    host.observe(pending.plan)
}

fn build_reply(plan: &Plan, outcome: &ExecutionOutcome) -> Reply {
    let delivered = outcome.partial_events > 0;
    let mut fields = Map::new();
    fields.insert("request_id".into(), json!(plan.request_id));
    fields.insert("delivered".into(), json!(delivered));
    fields.insert("completed_steps".into(), json!(outcome.completed_steps));
    fields.insert("partial_events".into(), json!(outcome.partial_events));
    fields.insert("total_events".into(), json!(outcome.total_events));
    fields.insert("released_inputs".into(), json!(outcome.released_inputs));
    fields.insert("stuck_inputs".into(), json!(outcome.stuck_inputs));
    fields.insert("auto_resume".into(), json!(false));

    if let Some(reason) = outcome.stop {
        fields.insert("status".into(), json!(Status::Interrupted));
        fields.insert("interrupted_by".into(), json!(reason.label()));
        let mut reply = Reply::failure(Value::Null, reason.code(), "sequence interrupted");
        reply.fields = fields;
        reply
    } else {
        fields.insert("status".into(), json!(Status::Applied));
        Reply::success(Value::Null, fields)
    }
}
