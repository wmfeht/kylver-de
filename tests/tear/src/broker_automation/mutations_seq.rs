// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_broker::grants::{Access, Caller, Grants, Revocation, Target};
use kylver_broker::mutations::{self, DeliveryError, History, Lookup, MutationKey, Plan};
use kylver_broker::sequences::{
    ActivityEvent, DispatchItem, GuardState, HeldInput, InterruptionTrigger, SequenceContext,
    SequenceHost, SequenceLimits, SequenceRequest, StepBinding, execute_sequence,
};
use kylver_protocol::automation::command::{
    Act, Action, After, Event as InputEvent, Input, KeyAction, Modifier, Mutation, Recipient,
    Sequence, Step,
};
use kylver_protocol::automation::{
    Capability, ErrorCode, Isolation, Operation, Reply, Status, TargetRef,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::BrokerApp;

pub(super) struct HistoryInput {
    pub req_id: String,
    pub payload_tag: u8,
    pub dry_run: bool,
    pub deliver_mode: u8,
}

pub(super) struct SeqInput {
    pub req_id: String,
    pub dry_run: bool,
    pub interrupt_kind: u8,
    pub hold_key_and_button: bool,
}

pub(super) fn history_op(app: &mut BrokerApp, input: HistoryInput) {
    app.err = run_history_op(&mut app.history, input).err();
}

fn run_history_op(history: &mut History, input: HistoryInput) -> Result<(), (String, String)> {
    let digest: [u8; 32] = Sha256::digest([input.payload_tag]).into();
    let key = MutationKey {
        request_id: &input.req_id,
        op: Operation::UiAct,
        digest,
    };
    match history.check(&key, true, || Ok(())) {
        Ok(Lookup::New) => settle_new_mutation(history, &key, &input),
        Ok(Lookup::Replay(_)) | Ok(Lookup::Unknown(_)) | Err(ErrorCode::RequestConflict) => Ok(()),
        other => Err((
            "mutation-history-unexpected".to_owned(),
            format!("unexpected history check result: {other:?}"),
        )),
    }
}

fn settle_new_mutation(
    history: &mut History,
    key: &MutationKey<'_>,
    input: &HistoryInput,
) -> Result<(), (String, String)> {
    history
        .reserve(key)
        .map_err(|_| ("mutation-reserve".to_owned(), "reserve failed".to_owned()))?;
    let plan = Plan {
        op: Operation::UiAct,
        request_id: input.req_id.clone(),
        dry_run: input.dry_run,
        target_ref: Some("ref-1".to_owned()),
        pending_dependent_checks: Vec::new(),
        observation: None,
    };
    let reply = mutations::settle(
        history,
        &plan,
        |_| deliver_outcome(input.deliver_mode),
        |_| Ok(json!({})),
    )
    .map_err(|e| {
        (
            "mutation-settle".to_owned(),
            format!("settle failed: {e:?}"),
        )
    })?;
    if input.dry_run && reply.fields.get("status") != Some(&json!(Status::Rehearsed)) {
        return Err((
            "mutation-dry-run-rehearsed".to_owned(),
            format!("dry-run did not produce Rehearsed: {reply:?}"),
        ));
    }
    verify_history_replay(history, key, input, &reply)
}

fn deliver_outcome(mode: u8) -> Result<(Status, bool), DeliveryError> {
    match mode % 3 {
        0 => Ok((Status::Applied, true)),
        1 => Err(DeliveryError::Rejected(ErrorCode::Denied)),
        _ => Err(DeliveryError::Unknown(ErrorCode::Timeout)),
    }
}

fn verify_history_replay(
    history: &History,
    key: &MutationKey<'_>,
    input: &HistoryInput,
    reply: &Reply,
) -> Result<(), (String, String)> {
    let replay = history.check(key, true, || Ok(()));
    if !input.dry_run && input.deliver_mode % 3 == 2 {
        if !matches!(replay, Ok(Lookup::Unknown(ErrorCode::Timeout))) {
            return Err((
                "mutation-unknown-replay".to_owned(),
                format!("expected Unknown replay, got {replay:?}"),
            ));
        }
        return Ok(());
    }
    if !matches!(replay, Ok(Lookup::Replay(ref r)) if r == reply) {
        return Err((
            "mutation-replay-exact".to_owned(),
            format!("replay did not match settled reply: {replay:?}"),
        ));
    }
    Ok(())
}

struct MockSeqHost {
    now: Instant,
    tick: usize,
    interrupt_kind: u8,
    released: Vec<HeldInput>,
}

impl SequenceHost for MockSeqHost {
    fn resolve_step(&mut self, _: usize, _: &Step) -> Result<StepBinding, ErrorCode> {
        Ok(StepBinding {
            target: Target::Surface("surf-a".to_owned()),
            generation: 1,
            revision: 1,
            window: Some("w1".to_owned()),
        })
    }

    fn sample_guard(&mut self) -> GuardState {
        let mut activities = vec![
            ActivityEvent::PhysicalPointerMotion { dx: 3, dy: -2 },
            ActivityEvent::UnrelatedUserInput,
        ];
        let mut focused_window = Some("w1".to_owned());
        if self.tick >= 1 {
            apply_mock_interrupt(self.interrupt_kind, &mut activities, &mut focused_window);
        }
        self.tick += 1;
        GuardState {
            now: self.now,
            focused_window,
            output_id: 1,
            output_epoch: 1,
            structural_revision: 1,
            blocking_modal: None,
            modal_parent: None,
            activities,
        }
    }

    fn dispatch_event(&mut self, _: DispatchItem<'_>) -> Result<(), InterruptionTrigger> {
        Ok(())
    }

    fn release_input(&mut self, input: &HeldInput) -> bool {
        self.released.push(input.clone());
        true
    }

    fn observe(&mut self, _: &mutations::ObservationPlan) -> Result<Value, ErrorCode> {
        Ok(json!({ "surface": "surf-a" }))
    }
}

fn apply_mock_interrupt(
    kind: u8,
    activities: &mut Vec<ActivityEvent>,
    focused_window: &mut Option<String>,
) {
    match kind % 4 {
        1 => activities.push(ActivityEvent::Interruption(
            InterruptionTrigger::StopBadgeClick,
        )),
        2 => activities.push(ActivityEvent::Interruption(InterruptionTrigger::Lock)),
        3 => *focused_window = Some("w-other".to_owned()),
        _ => {}
    }
}

fn seed_sequence_grants(caller: &Caller, now: Instant, deadline: Instant) -> Option<Grants> {
    let mut grants = Grants::new(caller.clone(), deadline).ok()?;
    for cap in [
        Capability::SemanticAct,
        Capability::ForegroundInput,
        Capability::Inspect,
    ] {
        let access = Access {
            capability: cap,
            target: Target::Surface("surf-a".to_owned()),
            generation: 1,
        };
        if let Ok(consent) = grants.request(caller, access, 4, now + Duration::from_secs(30), now) {
            let _ = grants.resolve(caller, consent, true, now);
        }
    }
    Some(grants)
}

fn build_sequence_steps(caller: &Caller, hold_inputs: bool) -> Vec<Step> {
    let mut steps = vec![Step::UiAct(Act {
        target: TargetRef::Bound {
            target: "btn-1".to_owned(),
        },
        action: Action::Activate,
        value: None,
        expected_revision: Some(1),
        preconditions: None,
    })];
    if hold_inputs && caller.isolation == Isolation::Sandboxed {
        steps.push(Step::InputPerform(Input {
            recipient: Recipient::Control(TargetRef::Bound {
                target: "btn-1".to_owned(),
            }),
            events: vec![
                InputEvent::Key {
                    key: "a".to_owned(),
                    mods: vec![Modifier::Shift],
                    action: Some(KeyAction::Down),
                },
                InputEvent::Down { down: 1 },
            ],
            expect_focus: Some("w1".to_owned()),
            expected_revision: Some(1),
            route: None,
        }));
    }
    steps
}

pub(super) fn execute_seq(app: &mut BrokerApp, input: SeqInput) {
    app.err = run_sequence(app, input).err();
}

fn run_sequence(app: &BrokerApp, input: SeqInput) -> Result<(), (String, String)> {
    let deadline = app.clock + Duration::from_secs(60);
    let Some(mut seq_grants) = seed_sequence_grants(&app.caller, app.clock, deadline) else {
        return Ok(());
    };
    let mut seq_history = History::new();
    let mutation = Mutation {
        request_id: input.req_id.clone(),
        operation: Sequence {
            window: Some("w1".to_owned()),
            steps: build_sequence_steps(&app.caller, input.hold_key_and_button),
        },
        dry_run: input.dry_run,
        observe_after: After::Ui,
        observation: None,
        until: None,
        timeout_ms: Some(1000),
    };
    let digest: [u8; 32] = Sha256::digest(input.req_id.as_bytes()).into();
    let req = SequenceRequest {
        mutation_key: MutationKey {
            request_id: &input.req_id,
            op: Operation::Sequence,
            digest,
        },
        mutation: &mutation,
        session_dry_run: false,
        limits: SequenceLimits::default(),
        session_deadline: deadline,
        observe_target: Some((Target::Surface("surf-a".to_owned()), 1)),
    };
    let mut host = MockSeqHost {
        now: app.clock,
        tick: 0,
        interrupt_kind: input.interrupt_kind,
        released: Vec::new(),
    };
    let mut ctx = SequenceContext {
        grants: &mut seq_grants,
        caller: &app.caller,
        history: &mut seq_history,
        now: app.clock,
    };
    let reply = execute_sequence(&mut ctx, &req, &mut host).map_err(|e| {
        (
            "seq-execute-ok".to_owned(),
            format!("execute_sequence failed: {e:?}"),
        )
    })?;
    verify_sequence_outcome(&input, &seq_grants, &reply)
}

fn expected_revocation(interrupt_kind: u8) -> Option<Revocation> {
    match interrupt_kind % 4 {
        1 => Some(Revocation::Stop),
        2 => Some(Revocation::Lock),
        _ => None,
    }
}

fn verify_sequence_outcome(
    input: &SeqInput,
    grants: &Grants,
    reply: &Reply,
) -> Result<(), (String, String)> {
    if input.dry_run {
        return Ok(());
    }
    if let Some(expected) = expected_revocation(input.interrupt_kind)
        && grants.revocation() != Some(expected)
    {
        return Err((
            "seq-interrupt-revokes".to_owned(),
            format!(
                "expected revocation {expected:?}, got {:?} ({reply:?})",
                grants.revocation()
            ),
        ));
    }
    let stuck = reply
        .fields
        .get("stuck_inputs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if stuck != 0 {
        return Err((
            "seq-releases-held-inputs".to_owned(),
            format!("sequence left {stuck} stuck inputs: {reply:?}"),
        ));
    }
    Ok(())
}
