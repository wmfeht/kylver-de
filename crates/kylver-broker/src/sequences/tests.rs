// SPDX-License-Identifier: MIT

use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use kylver_protocol::automation::command::{
    Act, Action, After, Desired, Event as InputEvent, Input, KeyAction, Modifier, Mutation,
    Recipient, Route, Sequence, Step,
};
use kylver_protocol::automation::{Capability, ErrorCode, Isolation, Operation, TargetRef};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::*;
use crate::grants::{Caller, Grants, Revocation, Target};
use crate::mutations::{History, MutationKey};

const TTL: Duration = Duration::from_secs(10);

type GuardMutator = fn(&mut GuardState);

struct TestHost {
    now: Instant,
    tick: usize,
    dispatched: usize,
    observed: usize,
    released: Vec<HeldInput>,
    fail_release: Vec<HeldInput>,
    activities_after: Option<(usize, Vec<ActivityEvent>)>,
    guard_mutate: Option<(usize, GuardMutator)>,
    forbid_execution: bool,
}

impl TestHost {
    fn new(now: Instant) -> Self {
        Self {
            now,
            tick: 0,
            dispatched: 0,
            observed: 0,
            released: Vec::new(),
            fail_release: Vec::new(),
            activities_after: None,
            guard_mutate: None,
            forbid_execution: false,
        }
    }
}

impl SequenceHost for TestHost {
    fn resolve_step(&mut self, _: usize, _: &Step) -> Result<StepBinding, ErrorCode> {
        if self.forbid_execution {
            panic!("must not re-resolve");
        }
        Ok(StepBinding {
            target: Target::Surface("s1".into()),
            generation: 7,
            revision: 3,
            window: Some("w1".into()),
        })
    }

    fn sample_guard(&mut self) -> GuardState {
        let mut guard = base_guard(self.now);
        let current = self.tick;
        self.tick += 1;
        if let Some((start, events)) = &self.activities_after
            && current >= *start
        {
            guard.activities.clone_from(events);
        }
        if let Some((start, mutate)) = self.guard_mutate
            && current >= start
        {
            mutate(&mut guard);
        }
        guard
    }

    fn dispatch_event(&mut self, _: DispatchItem<'_>) -> Result<(), InterruptionTrigger> {
        if self.forbid_execution {
            panic!("must not dispatch");
        }
        self.dispatched += 1;
        Ok(())
    }

    fn release_input(&mut self, input: &HeldInput) -> bool {
        if self.fail_release.contains(input) {
            return false;
        }
        self.released.push(input.clone());
        true
    }

    fn observe(&mut self, _: &ObservationPlan) -> Result<Value, ErrorCode> {
        if self.forbid_execution {
            panic!("must not observe");
        }
        self.observed += 1;
        Ok(json!({"surface": "s1"}))
    }
}

fn caller() -> Caller {
    Caller {
        uid: 1000,
        pid: NonZeroU32::new(88).expect("pid"),
        process_generation: 5,
        session: "seq-s1".into(),
        isolation: Isolation::Sandboxed,
    }
}

fn approve(grants: &mut Grants, who: &Caller, access: Access, now: Instant) {
    let consent = grants
        .request(who, access, 1, now + TTL, now)
        .expect("consent");
    grants.resolve(who, consent, true, now).expect("approve");
}

fn key(request_id: &str) -> MutationKey<'_> {
    MutationKey {
        request_id,
        op: Operation::Sequence,
        digest: Sha256::digest(request_id.as_bytes()).into(),
    }
}

fn base_guard(now: Instant) -> GuardState {
    GuardState {
        now,
        focused_window: Some("w1".into()),
        output_id: 1,
        output_epoch: 10,
        structural_revision: 3,
        blocking_modal: None,
        modal_parent: None,
        activities: Vec::new(),
    }
}

fn key_step(key_name: &str, mods: Vec<Modifier>, action: KeyAction) -> Step {
    Step::InputPerform(Input {
        recipient: Recipient::Control(TargetRef::Bound {
            target: "w1".into(),
        }),
        route: Some(Route::Target),
        expected_revision: Some(3),
        expect_focus: Some("w1".into()),
        events: vec![InputEvent::Key {
            key: key_name.into(),
            mods,
            action: Some(action),
        }],
    })
}

fn act_step(action: Action, value: Option<Desired>) -> Step {
    Step::UiAct(Act {
        target: TargetRef::Bound {
            target: "btn".into(),
        },
        expected_revision: Some(3),
        preconditions: None,
        action,
        value,
    })
}

fn mutation(request_id: &str, steps: Vec<Step>, observe_after: After) -> Mutation<Sequence> {
    Mutation {
        request_id: request_id.into(),
        dry_run: false,
        observe_after,
        observation: None,
        until: None,
        timeout_ms: Some(2000),
        operation: Sequence {
            window: Some("w1".into()),
            steps,
        },
    }
}

fn access(capability: Capability) -> Access {
    Access {
        capability,
        target: Target::Surface("s1".into()),
        generation: 7,
    }
}

fn request<'a>(
    seq: &'a Mutation<Sequence>,
    req_key: MutationKey<'a>,
    now: Instant,
    limits: SequenceLimits,
) -> SequenceRequest<'a> {
    SequenceRequest {
        mutation_key: req_key,
        mutation: seq,
        session_dry_run: false,
        limits,
        session_deadline: now + TTL,
        observe_target: Some((Target::Surface("s1".into()), 7)),
    }
}

#[test]
fn valid_sequence_completes_with_exact_counts_and_zero_stuck_inputs() {
    let now = Instant::now();
    let who = caller();
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    approve(&mut grants, &who, access(Capability::SemanticAct), now);
    approve(&mut grants, &who, access(Capability::Inspect), now);
    let mut history = History::new();
    let mut host = TestHost::new(now);

    let seq = mutation(
        "seq-ok",
        vec![
            Step::InputPerform(Input {
                recipient: Recipient::Control(TargetRef::Bound {
                    target: "w1".into(),
                }),
                route: Some(Route::Target),
                expected_revision: Some(3),
                expect_focus: Some("w1".into()),
                events: vec![
                    InputEvent::Text { text: "hi".into() },
                    InputEvent::Key {
                        key: "Return".into(),
                        mods: Vec::new(),
                        action: Some(KeyAction::Press),
                    },
                ],
            }),
            act_step(Action::Click, None),
        ],
        After::Ui,
    );
    let mut ctx = SequenceContext {
        grants: &mut grants,
        caller: &who,
        history: &mut history,
        now,
    };
    let reply = execute_sequence(
        &mut ctx,
        &request(&seq, key("seq-ok"), now, SequenceLimits::default()),
        &mut host,
    )
    .expect("sequence ok");

    assert_eq!(
        (
            reply.ok,
            host.dispatched,
            host.observed,
            host.released.len(),
            reply.fields["status"].as_str(),
        ),
        (true, 3, 1, 0, Some("applied"))
    );
    assert_eq!(
        (
            reply.fields["completed_steps"].as_u64(),
            reply.fields["partial_events"].as_u64(),
            reply.fields["stuck_inputs"].as_u64(),
            reply.fields["auto_resume"].as_bool(),
            reply.fields["observation"]["phase"].as_str(),
        ),
        (Some(2), Some(3), Some(0), Some(false), Some("after"))
    );
}

fn invalid_tail_cases() -> Vec<(&'static str, Vec<Step>, ErrorCode)> {
    vec![
        (
            "bad-action-value",
            vec![
                key_step("a", Vec::new(), KeyAction::Press),
                act_step(Action::Click, Some(Desired::Toggle(true))),
            ],
            ErrorCode::InvalidArgument,
        ),
        (
            "bad-route",
            vec![
                key_step("a", Vec::new(), KeyAction::Press),
                Step::InputPerform(Input {
                    recipient: Recipient::Control(TargetRef::Bound {
                        target: "w1".into(),
                    }),
                    route: Some(Route::Compositor),
                    expected_revision: None,
                    expect_focus: None,
                    events: vec![InputEvent::Click { click: true }],
                }),
            ],
            ErrorCode::Unsupported,
        ),
        (
            "missing-tail-capability",
            vec![
                key_step("a", Vec::new(), KeyAction::Press),
                act_step(Action::Click, None),
            ],
            ErrorCode::Denied,
        ),
        (
            "unsupported-live-event",
            vec![
                key_step("a", Vec::new(), KeyAction::Press),
                Step::InputPerform(Input {
                    recipient: Recipient::Control(TargetRef::Bound {
                        target: "w1".into(),
                    }),
                    route: None,
                    expected_revision: None,
                    expect_focus: None,
                    events: vec![InputEvent::Hover { hover: true }],
                }),
            ],
            ErrorCode::Unsupported,
        ),
    ]
}

#[test]
fn invalid_tails_fail_preflight_with_zero_events_and_zero_grant_consumption() {
    let now = Instant::now();
    let who = caller();
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    let mut history = History::new();
    for (req_id, steps, expected) in invalid_tail_cases() {
        let seq = mutation(req_id, steps, After::None);
        let mut host = TestHost::new(now);
        let mut ctx = SequenceContext {
            grants: &mut grants,
            caller: &who,
            history: &mut history,
            now,
        };
        let err = execute_sequence(
            &mut ctx,
            &request(&seq, key(req_id), now, SequenceLimits::default()),
            &mut host,
        )
        .expect_err("invalid tail");
        assert_eq!((err, host.dispatched, history.len()), (expected, 0, 0));
    }
    assert!(
        grants
            .has_active(&who, &access(Capability::ForegroundInput), now)
            .is_ok()
    );
}

#[test]
fn limit_and_observation_preflight_failures_leave_grants_intact() {
    let now = Instant::now();
    let who = caller();
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    let mut history = History::new();
    let mut host = TestHost::new(now);

    let seq = mutation(
        "too-many-events",
        vec![
            key_step("a", Vec::new(), KeyAction::Press),
            key_step("b", Vec::new(), KeyAction::Press),
        ],
        After::None,
    );
    let over_events = SequenceLimits {
        max_events: 1,
        ..SequenceLimits::default()
    };
    let mut ctx = SequenceContext {
        grants: &mut grants,
        caller: &who,
        history: &mut history,
        now,
    };
    let err = execute_sequence(
        &mut ctx,
        &request(&seq, key("too-many-events"), now, over_events),
        &mut host,
    )
    .expect_err("event limit");
    assert_eq!((err, host.dispatched), (ErrorCode::InvalidArgument, 0));

    let obs_seq = mutation(
        "missing-obs-cap",
        vec![key_step("a", Vec::new(), KeyAction::Press)],
        After::Screenshot,
    );
    let err = execute_sequence(
        &mut ctx,
        &request(
            &obs_seq,
            key("missing-obs-cap"),
            now,
            SequenceLimits::default(),
        ),
        &mut host,
    )
    .expect_err("missing screenshot grant");
    assert_eq!((err, host.dispatched), (ErrorCode::Denied, 0));
    assert!(
        grants
            .has_active(&who, &access(Capability::ForegroundInput), now)
            .is_ok()
    );
}

#[test]
fn physical_pointer_jitter_and_unrelated_input_do_not_interrupt_sequence() {
    let now = Instant::now();
    let who = caller();
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    let mut history = History::new();
    let mut host = TestHost::new(now);
    host.activities_after = Some((
        1,
        vec![
            ActivityEvent::PhysicalPointerMotion { dx: 12, dy: -7 },
            ActivityEvent::UnrelatedUserInput,
        ],
    ));

    let seq = mutation(
        "seq-jitter-ok",
        vec![
            key_step("a", Vec::new(), KeyAction::Press),
            key_step("b", Vec::new(), KeyAction::Press),
            key_step("c", Vec::new(), KeyAction::Press),
        ],
        After::None,
    );
    let mut ctx = SequenceContext {
        grants: &mut grants,
        caller: &who,
        history: &mut history,
        now,
    };
    let reply = execute_sequence(
        &mut ctx,
        &request(&seq, key("seq-jitter-ok"), now, SequenceLimits::default()),
        &mut host,
    )
    .expect("must survive jitter");

    assert_eq!(
        (
            reply.ok,
            host.dispatched,
            reply.fields["status"].as_str(),
            reply.fields["completed_steps"].as_u64(),
            reply.fields["partial_events"].as_u64(),
        ),
        (true, 3, Some("applied"), Some(3), Some(3))
    );
}

fn held_input_sequence(req_id: &str) -> Mutation<Sequence> {
    mutation(
        req_id,
        vec![
            Step::InputPerform(Input {
                recipient: Recipient::Control(TargetRef::Bound {
                    target: "w1".into(),
                }),
                route: Some(Route::Target),
                expected_revision: Some(3),
                expect_focus: Some("w1".into()),
                events: vec![
                    InputEvent::Down { down: 1 },
                    InputEvent::Key {
                        key: "a".into(),
                        mods: vec![Modifier::Ctrl, Modifier::Shift],
                        action: Some(KeyAction::Down),
                    },
                ],
            }),
            key_step("b", Vec::new(), KeyAction::Press),
        ],
        After::Ui,
    )
}

fn run_trigger_case(
    trigger: InterruptionTrigger,
    expected_code: ErrorCode,
    expected_rev: Revocation,
) {
    let now = Instant::now();
    let who = caller();
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    approve(&mut grants, &who, access(Capability::Inspect), now);
    let mut history = History::new();
    let mut host = TestHost::new(now);
    host.activities_after = Some((3, vec![ActivityEvent::Interruption(trigger)]));

    let req_id = format!("seq-{}", trigger.as_str());
    let seq = held_input_sequence(&req_id);
    let req = request(&seq, key(&req_id), now, SequenceLimits::default());
    let mut ctx = SequenceContext {
        grants: &mut grants,
        caller: &who,
        history: &mut history,
        now,
    };
    let reply = execute_sequence(&mut ctx, &req, &mut host).expect("interrupted reply");
    assert_eq!(
        (
            reply.ok,
            reply.error.expect("error").code,
            ctx.grants.revocation(),
            host.dispatched,
            host.observed,
        ),
        (false, expected_code, Some(expected_rev), 2, 0)
    );
    assert_eq!(
        (
            reply.fields["interrupted_by"].as_str(),
            reply.fields["completed_steps"].as_u64(),
            reply.fields["partial_events"].as_u64(),
            reply.fields["stuck_inputs"].as_u64(),
            reply.fields["observation_error"]["code"].as_str(),
        ),
        (
            Some(trigger.as_str()),
            Some(1),
            Some(2),
            Some(0),
            Some("revoked")
        )
    );
    assert_eq!(
        host.released,
        vec![
            HeldInput::Key("a".into()),
            HeldInput::Modifier(Modifier::Shift),
            HeldInput::Modifier(Modifier::Ctrl),
            HeldInput::Button(1),
        ]
    );
    host.forbid_execution = true;
    assert_eq!(
        execute_sequence(&mut ctx, &req, &mut host)
            .expect_err("must reject replay after revocation"),
        ErrorCode::Revoked
    );
}

#[test]
fn every_interruption_trigger_stops_releases_lifo_and_omits_revoked_observation() {
    let triggers = [
        (
            InterruptionTrigger::StopBadgeClick,
            ErrorCode::Interrupted,
            Revocation::Stop,
        ),
        (
            InterruptionTrigger::StopChord,
            ErrorCode::Interrupted,
            Revocation::Stop,
        ),
        (
            InterruptionTrigger::Lock,
            ErrorCode::SessionLocked,
            Revocation::Lock,
        ),
        (
            InterruptionTrigger::Disconnect,
            ErrorCode::Revoked,
            Revocation::Disconnect,
        ),
        (
            InterruptionTrigger::ProcessDeath,
            ErrorCode::Revoked,
            Revocation::Disconnect,
        ),
        (
            InterruptionTrigger::Expiry,
            ErrorCode::Timeout,
            Revocation::Timeout,
        ),
    ];
    for (trigger, code, rev) in triggers {
        run_trigger_case(trigger, code, rev);
    }
}

fn run_guard_case(
    label: &str,
    mutate: fn(&mut GuardState),
    expected_code: ErrorCode,
    expected_reason: &str,
) {
    let now = Instant::now();
    let who = caller();
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    approve(&mut grants, &who, access(Capability::Inspect), now);
    let mut history = History::new();
    let mut host = TestHost::new(now);
    host.guard_mutate = Some((2, mutate));

    let req_id = format!("seq-guard-{label}");
    let seq = mutation(
        &req_id,
        vec![
            key_step("a", Vec::new(), KeyAction::Press),
            key_step("b", Vec::new(), KeyAction::Press),
        ],
        After::Ui,
    );
    let req = request(&seq, key(&req_id), now, SequenceLimits::default());
    let mut ctx = SequenceContext {
        grants: &mut grants,
        caller: &who,
        history: &mut history,
        now,
    };
    let reply = execute_sequence(&mut ctx, &req, &mut host).expect("guard reply");
    assert_eq!(
        (
            reply.ok,
            reply.error.as_ref().expect("err").code,
            reply.fields["interrupted_by"].as_str(),
            host.dispatched,
            host.observed,
        ),
        (false, expected_code, Some(expected_reason), 1, 1)
    );
    assert_eq!(
        (
            reply.fields["completed_steps"].as_u64(),
            reply.fields["partial_events"].as_u64(),
            reply.fields["observation"]["phase"].as_str(),
        ),
        (Some(1), Some(1), Some("after"))
    );
    host.forbid_execution = true;
    assert_eq!(
        execute_sequence(&mut ctx, &req, &mut host).expect("replay"),
        reply
    );
}

#[test]
fn guard_interruptions_emit_one_observation_and_refuse_auto_resume() {
    let cases: [(&str, GuardMutator, ErrorCode, &str); 4] = [
        (
            "focus",
            |g| g.focused_window = Some("other".into()),
            ErrorCode::Blocked,
            "focus_changed",
        ),
        (
            "epoch",
            |g| g.output_epoch += 1,
            ErrorCode::StaleFrame,
            "output_epoch_changed",
        ),
        (
            "revision",
            |g| g.structural_revision += 1,
            ErrorCode::StaleFrame,
            "structural_revision_changed",
        ),
        (
            "modal",
            |g| {
                g.blocking_modal = Some("modal-1".into());
                g.modal_parent = Some("w1".into());
            },
            ErrorCode::Blocked,
            "blocking_modal",
        ),
    ];
    for (label, mutate, code, reason) in cases {
        run_guard_case(label, mutate, code, reason);
    }
}

#[test]
fn held_inputs_release_is_lifo_and_idempotent() {
    let mut held = HeldInputs::new();
    held.record_before(&InputEvent::Down { down: 1 });
    held.record_before(&InputEvent::Key {
        key: "s".into(),
        mods: vec![Modifier::Ctrl, Modifier::Alt],
        action: Some(KeyAction::Down),
    });
    let mut out = Vec::new();
    let first = held.release_all(&mut |item| {
        out.push(item.clone());
        true
    });
    assert_eq!(
        first,
        vec![
            HeldInput::Key("s".into()),
            HeldInput::Modifier(Modifier::Alt),
            HeldInput::Modifier(Modifier::Ctrl),
            HeldInput::Button(1),
        ]
    );
    assert!(held.is_empty());
    assert!(
        held.release_all(&mut |_| panic!("second release must be no-op"))
            .is_empty()
    );
}

#[test]
fn failed_release_tracks_stuck_inputs_and_retries_cleanly() {
    let mut held = HeldInputs::new();
    held.record_before(&InputEvent::Down { down: 1 });
    held.record_before(&InputEvent::Key {
        key: "a".into(),
        mods: vec![Modifier::Ctrl, Modifier::Shift],
        action: Some(KeyAction::Down),
    });
    let released = held.release_all(&mut |item| {
        !matches!(
            item,
            HeldInput::Modifier(Modifier::Shift) | HeldInput::Button(1)
        )
    });
    assert_eq!(
        released,
        vec![
            HeldInput::Key("a".into()),
            HeldInput::Modifier(Modifier::Ctrl)
        ]
    );
    assert_eq!(
        held.as_slice(),
        &[HeldInput::Button(1), HeldInput::Modifier(Modifier::Shift)]
    );
    let retried = held.release_all(&mut |_| true);
    assert_eq!(
        retried,
        vec![HeldInput::Modifier(Modifier::Shift), HeldInput::Button(1)]
    );
    assert!(held.is_empty());

    let now = Instant::now();
    let who = caller();
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    approve(&mut grants, &who, access(Capability::Inspect), now);
    let mut history = History::new();
    let mut host = TestHost::new(now);
    host.activities_after = Some((
        3,
        vec![ActivityEvent::Interruption(
            InterruptionTrigger::StopBadgeClick,
        )],
    ));
    host.fail_release = vec![HeldInput::Modifier(Modifier::Ctrl)];
    let seq = held_input_sequence("seq-stuck");
    let req = request(&seq, key("seq-stuck"), now, SequenceLimits::default());
    let mut ctx = SequenceContext {
        grants: &mut grants,
        caller: &who,
        history: &mut history,
        now,
    };
    let reply = execute_sequence(&mut ctx, &req, &mut host).expect("stuck reply");
    assert_eq!(
        (
            reply.fields["released_inputs"].as_u64(),
            reply.fields["stuck_inputs"].as_u64(),
        ),
        (Some(3), Some(1))
    );
}

#[test]
fn interruption_in_final_observation_sample_revokes_and_omits_observation() {
    let now = Instant::now();
    let who = caller();
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    approve(&mut grants, &who, access(Capability::Inspect), now);
    let mut history = History::new();
    let mut host = TestHost::new(now);
    host.activities_after = Some((
        2,
        vec![ActivityEvent::Interruption(InterruptionTrigger::StopChord)],
    ));

    let seq = mutation(
        "seq-final-stop",
        vec![key_step("a", Vec::new(), KeyAction::Press)],
        After::Ui,
    );
    let req = request(&seq, key("seq-final-stop"), now, SequenceLimits::default());
    let mut ctx = SequenceContext {
        grants: &mut grants,
        caller: &who,
        history: &mut history,
        now,
    };
    let reply = execute_sequence(&mut ctx, &req, &mut host).expect("reply");
    assert_eq!(
        (
            host.dispatched,
            host.observed,
            ctx.grants.revocation(),
            reply.fields["observation_error"]["code"].as_str(),
            reply.fields.get("observation").is_none(),
        ),
        (1, 0, Some(Revocation::Stop), Some("revoked"), true)
    );
}

fn assert_history_denied<'a>(
    ctx: &mut SequenceContext<'a>,
    req: &SequenceRequest<'_>,
    host: &mut TestHost,
    (who, other): (&'a Caller, &'a Caller),
) {
    ctx.caller = other;
    assert_eq!(
        execute_sequence(ctx, req, host).expect_err("caller mismatch"),
        ErrorCode::Denied
    );
    ctx.caller = who;
    ctx.grants.invalidate(&Target::Surface("s1".into()));
    assert_eq!(
        execute_sequence(ctx, req, host).expect_err("invalidated grant"),
        ErrorCode::Denied
    );
}

fn single_key_mutation(request_id: &str, after: After) -> Mutation<Sequence> {
    mutation(
        request_id,
        vec![key_step("a", Vec::new(), KeyAction::Press)],
        after,
    )
}

#[test]
fn history_lookup_rejects_caller_mismatch_and_invalidated_grants() {
    let now = Instant::now();
    let who = caller();
    let other = Caller {
        session: "seq-other".into(),
        ..who.clone()
    };
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    approve(&mut grants, &who, access(Capability::Inspect), now);
    let mut history = History::new();
    let mut host = TestHost::new(now);

    let seq = single_key_mutation("seq-replay-auth", After::Ui);
    let req = request(&seq, key("seq-replay-auth"), now, SequenceLimits::default());
    let mut ctx = SequenceContext {
        grants: &mut grants,
        caller: &who,
        history: &mut history,
        now,
    };
    let first = execute_sequence(&mut ctx, &req, &mut host).expect("first ok");
    host.forbid_execution = true;
    assert_eq!(
        execute_sequence(&mut ctx, &req, &mut host).expect("replay ok"),
        first
    );
    assert_history_denied(&mut ctx, &req, &mut host, (&who, &other));

    let inflight_key = key("seq-inflight");
    let inflight_seq = single_key_mutation("seq-inflight", After::None);
    let inflight_req = request(&inflight_seq, inflight_key, now, SequenceLimits::default());
    ctx.history
        .reserve(&inflight_key)
        .expect("reserve inflight");
    ctx.history
        .set_auth_tag(inflight_key.request_id, ctx.grants.invalidation_epoch());
    assert_history_denied(&mut ctx, &inflight_req, &mut host, (&who, &other));

    let unknown_key = key("seq-unknown");
    let unknown_seq = single_key_mutation("seq-unknown", After::None);
    let unknown_req = request(&unknown_seq, unknown_key, now, SequenceLimits::default());
    ctx.history.reserve(&unknown_key).expect("reserve unknown");
    ctx.history
        .set_auth_tag(unknown_key.request_id, ctx.grants.invalidation_epoch());
    ctx.history
        .mark_unknown(unknown_key.request_id, ErrorCode::Timeout)
        .expect("mark unknown");
    assert_history_denied(&mut ctx, &unknown_req, &mut host, (&who, &other));

    let untagged_key = key("seq-untagged");
    let untagged_seq = single_key_mutation("seq-untagged", After::None);
    let untagged_req = request(&untagged_seq, untagged_key, now, SequenceLimits::default());
    ctx.history
        .reserve(&untagged_key)
        .expect("reserve untagged");
    assert_eq!(
        execute_sequence(&mut ctx, &untagged_req, &mut host).expect_err("untagged entry denied"),
        ErrorCode::Denied
    );
}

#[test]
fn timeout_overflow_and_zero_max_sequence_ms_fail_preflight() {
    let now = Instant::now();
    let who = caller();
    let mut grants = Grants::new(who.clone(), now + TTL).expect("grants");
    approve(&mut grants, &who, access(Capability::ForegroundInput), now);
    let mut history = History::new();
    let mut host = TestHost::new(now);

    let mut zero_ms = SequenceLimits::default();
    zero_ms.base.max_sequence_ms = 0;
    let seq = mutation(
        "seq-zero-ms",
        vec![key_step("a", Vec::new(), KeyAction::Press)],
        After::None,
    );
    let mut ctx = SequenceContext {
        grants: &mut grants,
        caller: &who,
        history: &mut history,
        now,
    };
    assert_eq!(
        execute_sequence(
            &mut ctx,
            &request(&seq, key("seq-zero-ms"), now, zero_ms),
            &mut host
        )
        .expect_err("zero max_sequence_ms"),
        ErrorCode::InvalidArgument
    );

    let mut huge_ms = SequenceLimits::default();
    huge_ms.base.max_sequence_ms = u64::MAX;
    let mut overflow_seq = mutation(
        "seq-overflow-ms",
        vec![key_step("a", Vec::new(), KeyAction::Press)],
        After::None,
    );
    overflow_seq.timeout_ms = Some(u64::MAX);
    let result = execute_sequence(
        &mut ctx,
        &request(&overflow_seq, key("seq-overflow-ms"), now, huge_ms),
        &mut host,
    );
    if now.checked_add(Duration::from_millis(u64::MAX)).is_none() {
        assert_eq!(
            result.expect_err("overflow timeout"),
            ErrorCode::InvalidArgument
        );
    } else {
        assert!(result.expect("large timeout without overflow").ok);
    }
}
