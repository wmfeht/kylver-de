// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{Environment, Isolation, OutcomeStrength, Request};

use super::*;
use crate::grants::{Caller, Grants, Revocation};

fn decode(value: Value) -> TypedRequest {
    serde_json::from_value::<Request>(value)
        .expect("request")
        .decode(Environment::Live, OutcomeStrength::Accepted)
        .expect("decode")
}

fn key_of(value: Value) -> (Operation, String, [u8; 32]) {
    let req = decode(value);
    let (key, _) = mutation_key(&req).expect("digest").expect("mutation");
    (key.op, key.request_id.to_owned(), key.digest)
}

fn as_key<'a>(id: &'a str, op: Operation, digest: [u8; 32]) -> MutationKey<'a> {
    MutationKey {
        request_id: id,
        op,
        digest,
    }
}

fn caller() -> Caller {
    Caller {
        uid: 1000,
        pid: NonZeroU32::new(42).expect("pid"),
        process_generation: 1,
        session: "s1".into(),
        isolation: Isolation::LocalUnconfined,
    }
}

fn approve(grants: &mut Grants, access: Access, uses: u16, now: Instant) {
    let consent = grants
        .request(&caller(), access, uses, now + Duration::from_secs(5), now)
        .expect("consent");
    grants
        .resolve(&caller(), consent, true, now)
        .expect("approve");
}

fn applied_reply(id: Value, request_id: &str) -> Reply {
    Reply::success(
        id,
        json!({"request_id":request_id,"status":"applied","delivered":true})
            .as_object()
            .expect("obj")
            .clone(),
    )
}

fn sample_plan(op: Operation, request_id: &str, dry_run: bool) -> Plan {
    Plan {
        op,
        request_id: request_id.into(),
        dry_run,
        target_ref: Some("w1".into()),
        pending_dependent_checks: Vec::new(),
        observation: None,
    }
}

#[test]
fn history_is_bounded_at_256_entries() {
    let mut history = History::new();
    for i in 0..HISTORY_LIMIT {
        let (op, id, digest) = key_of(json!({
            "id": i, "op": "ui.act", "request_id": format!("r{i}"), "ref": "w1", "action": "click"
        }));
        let key = as_key(&id, op, digest);
        assert_eq!(history.check(&key, true, || Ok(())), Ok(Lookup::New));
        let refused = Reply::failure(json!(i), ErrorCode::Denied, "no grant");
        history.record_refusal(&key, refused).expect("record");
    }
    assert_eq!(history.len(), HISTORY_LIMIT);

    let (op, id, digest) = key_of(json!({
        "id": 999, "op": "ui.act", "request_id": "overflow", "ref": "w1", "action": "click"
    }));
    let extra = as_key(&id, op, digest);
    assert_eq!(
        history.check(&extra, true, || Ok(())),
        Err(ErrorCode::Unavailable)
    );
    assert_eq!(history.reserve(&extra), Err(ErrorCode::Unavailable));
}

#[test]
fn canonical_argument_mismatch_returns_request_conflict() {
    let mut history = History::new();
    let (op, id, digest) = key_of(json!({
        "id": 1, "op": "ui.act", "request_id": "m1", "ref": "d1", "action": "set_muted", "value": true
    }));
    let base = as_key(&id, op, digest);
    let cached = applied_reply(json!(1), "m1");
    history
        .record_refusal(&base, cached.clone())
        .expect("record");

    let (eq_op, eq_id, eq_digest) = key_of(json!({
        "id": 2, "op": "ui.act", "request_id": "m1", "ref": "d1", "action": "set_muted", "value": true, "dry_run": false
    }));
    assert_eq!(
        history.check(&as_key(&eq_id, eq_op, eq_digest), true, || Ok(())),
        Ok(Lookup::Replay(cached))
    );

    for changed in [
        json!({"id": 3, "op": "ui.act", "request_id": "m1", "ref": "d1", "action": "set_muted", "value": false}),
        json!({"id": 4, "op": "ui.act", "request_id": "m1", "ref": "d1", "action": "set_muted", "value": true, "dry_run": true}),
        json!({"id": 5, "op": "ui.act", "request_id": "m1", "ref": "d1", "action": "set_muted", "value": true, "require_strength": "accepted"}),
        json!({"id": 6, "op": "input.perform", "request_id": "m1", "ref": "d1", "events": [{"click": true}]}),
    ] {
        let (c_op, c_id, c_digest) = key_of(changed);
        assert_eq!(
            history.check(&as_key(&c_id, c_op, c_digest), true, || Ok(())),
            Err(ErrorCode::RequestConflict)
        );
    }
}

#[test]
fn replay_rechecks_session_liveness_and_grant_authority_without_mutating_entry() {
    let now = Instant::now();
    let mut grants = Grants::new(caller(), now + Duration::from_secs(10)).expect("grants");
    let access = Access {
        capability: Capability::SemanticAct,
        target: Target::Reference("w1".into()),
        generation: 1,
    };
    approve(&mut grants, access.clone(), 2, now);

    let mut history = History::new();
    let (op, id, digest) = key_of(json!({
        "id": 1, "op": "ui.act", "request_id": "act-1", "ref": "w1", "action": "click"
    }));
    let key = as_key(&id, op, digest);
    let plan = sample_plan(Operation::UiAct, "act-1", false);
    history.reserve(&key).expect("reserve");
    let applied = settle(
        &mut history,
        &plan,
        |_| Ok((Status::Applied, true)),
        |_| unreachable!(),
    )
    .expect("settle");
    assert_eq!(applied.fields["status"], "applied");

    let authorize = |grants: &mut Grants| grants.acquire(&caller(), &access, now).map(|_| ());
    assert_eq!(
        history.check(&key, true, || authorize(&mut grants)),
        Ok(Lookup::Replay(applied.clone()))
    );

    grants.invalidate(&access.target);
    assert_eq!(
        history.check(&key, true, || authorize(&mut grants)),
        Err(ErrorCode::Denied)
    );

    grants.revoke(Revocation::Lock);
    assert_eq!(
        history.check(&key, true, || authorize(&mut grants)),
        Err(ErrorCode::Revoked)
    );
    assert_eq!(
        history.check(&key, false, || Ok(())),
        Err(ErrorCode::Revoked)
    );
    let queried = history.query("act-1", true, || Ok(())).expect("query");
    assert_eq!(with_id(queried, json!(9)), with_id(applied, json!(9)));
}

#[test]
fn unknown_outcome_is_preserved_and_never_retried_or_overwritten() {
    let mut history = History::new();
    let (op, id, digest) = key_of(json!({
        "id": 1, "op": "ui.act", "request_id": "uncertain", "ref": "w1", "action": "click"
    }));
    let key = as_key(&id, op, digest);
    let plan = sample_plan(Operation::UiAct, "uncertain", false);
    history.reserve(&key).expect("reserve");

    let calls = Cell::new(0);
    let reply = settle(
        &mut history,
        &plan,
        |_| {
            calls.set(calls.get() + 1);
            Err(DeliveryError::Unknown(ErrorCode::Timeout))
        },
        |_| unreachable!(),
    )
    .expect("settle");
    let expected = json!({"request_id":"uncertain","status":"unknown","reason":"timeout"});
    assert_eq!(calls.get(), 1);
    assert_eq!(Value::Object(reply.fields), expected);

    assert_eq!(
        history.mark_unknown("uncertain", ErrorCode::Unavailable),
        Ok(())
    );
    assert_eq!(
        history.check(&key, true, || Ok(())),
        Ok(Lookup::Unknown(ErrorCode::Timeout))
    );
    assert_eq!(
        history.finish("uncertain", Reply::success(json!(2), Map::new())),
        Err(ErrorCode::RequestConflict)
    );
    let queried = history.query("uncertain", true, || Ok(())).expect("query");
    assert_eq!(Value::Object(with_id(queried, json!(7)).fields), expected);
}

#[test]
fn disconnect_marks_only_in_flight_entries_unknown_and_supports_wait_query() {
    let mut history = History::new();
    let (op1, id1, d1) = key_of(json!({
        "id": 1, "op": "ui.act", "request_id": "done", "ref": "w1", "action": "click"
    }));
    let (op2, id2, d2) = key_of(json!({
        "id": 2, "op": "ui.act", "request_id": "live", "ref": "w1", "action": "click"
    }));
    let done_reply = applied_reply(json!(1), "done");
    history
        .record_refusal(&as_key(&id1, op1, d1), done_reply.clone())
        .expect("done");
    history.reserve(&as_key(&id2, op2, d2)).expect("live");

    let in_flight = history.query("live", true, || Ok(())).expect("in flight");
    assert_eq!(
        Value::Object(in_flight.fields),
        json!({"request_id":"live","status":"unknown","in_flight":true})
    );
    assert_eq!(
        history.query("missing", true, || Err(ErrorCode::Denied)),
        Err(ErrorCode::Denied)
    );
    assert_eq!(
        history.query("missing", true, || Ok(())),
        Err(ErrorCode::NotFound)
    );
    assert_eq!(
        history.query("done", false, || Ok(())),
        Err(ErrorCode::Revoked)
    );

    history.mark_all_in_flight_unknown(ErrorCode::Interrupted);
    let after_done = history.query("done", true, || Ok(())).expect("done");
    assert_eq!(
        with_id(after_done, json!(14)),
        with_id(done_reply, json!(14))
    );
    let after_live = history.query("live", true, || Ok(())).expect("live");
    assert_eq!(
        Value::Object(after_live.fields),
        json!({"request_id":"live","status":"unknown","reason":"interrupted"})
    );
    assert_eq!(
        history.mark_unknown("done", ErrorCode::Timeout),
        Err(ErrorCode::RequestConflict)
    );
}

#[test]
fn observe_after_preflights_grant_before_mutating() {
    let now = Instant::now();
    let grants = Grants::new(caller(), now + Duration::from_secs(10)).expect("grants");
    let request = ObservationRequest {
        after: After::Screenshot,
        mutation_capability: Capability::SemanticAct,
        target: Target::Surface("surface-original".into()),
        generation: 3,
    };
    let mut grants = grants;
    let denied = preflight_observation(request, |access| {
        grants.acquire(&caller(), access, now).map(|_| ())
    });
    assert_eq!(denied, Err(ErrorCode::Denied));
}

#[test]
fn observe_after_binds_original_target_and_preserves_applied_on_failure() {
    let now = Instant::now();
    let mut grants = Grants::new(caller(), now + Duration::from_secs(10)).expect("grants");
    let original = Target::Surface("surface-original".into());
    let capture = Access {
        capability: Capability::Capture,
        target: original.clone(),
        generation: 3,
    };
    approve(&mut grants, capture, 1, now);
    let obs_plan = preflight_observation(
        ObservationRequest {
            after: After::Screenshot,
            mutation_capability: Capability::SemanticAct,
            target: original.clone(),
            generation: 3,
        },
        |access| grants.acquire(&caller(), access, now).map(|_| ()),
    )
    .expect("preflight")
    .expect("plan");

    let mut history = History::new();
    let (op, id, digest) = key_of(json!({
        "id": 1, "op": "ui.act", "request_id": "shot-1", "ref": "w1",
        "action": "click", "observe_after": "screenshot"
    }));
    history.reserve(&as_key(&id, op, digest)).expect("reserve");

    let current_focus = Cell::new("surface-original");
    let grants = std::cell::RefCell::new(grants);
    let observed_target = Cell::new(None);
    let deliveries = Cell::new(0);
    let plan = Plan {
        observation: Some(obs_plan),
        ..sample_plan(Operation::UiAct, "shot-1", false)
    };
    let reply = settle(
        &mut history,
        &plan,
        |_| {
            deliveries.set(deliveries.get() + 1);
            current_focus.set("surface-redirected");
            grants.borrow_mut().invalidate(&original);
            Ok((Status::Applied, true))
        },
        |bound| {
            observed_target.set(Some(bound.access.target.clone()));
            assert_eq!(current_focus.get(), "surface-redirected");
            grants
                .borrow_mut()
                .acquire(&caller(), &bound.access, now)
                .map(|_| json!({"surface": "surface-original"}))
        },
    )
    .expect("settle");
    assert_eq!(deliveries.get(), 1);
    assert_eq!(observed_target.into_inner(), Some(original));
    assert!(reply.ok && reply.error.is_none());
    assert_eq!(
        Value::Object(reply.fields),
        json!({
            "request_id": "shot-1",
            "ref": "w1",
            "status": "applied",
            "delivered": true,
            "observation_error": {"code": "denied"}
        })
    );
}

#[test]
fn rehearsal_shares_validation_reports_pending_checks_and_cannot_be_weakened() {
    assert_eq!(
        [
            effective_dry_run(true, false),
            effective_dry_run(true, true),
            effective_dry_run(false, true),
            effective_dry_run(false, false),
        ],
        [true, true, true, false]
    );

    let req = decode(json!({
        "id": 1, "op": "sequence", "request_id": "seq-1",
        "dry_run": false, "observe_after": "ui",
        "steps": [
            {"op": "ui.act", "ref": "b1", "action": "click"},
            {"op": "ui.act", "ref": "b2", "action": "click"},
            {"op": "input.perform", "ref": "f1", "events": [{"text": "ok"}]}
        ]
    }));
    let (key, request_dry_run) = mutation_key(&req).expect("key").expect("mutation");
    let obs_plan = ObservationPlan {
        after: After::Ui,
        access: Access {
            capability: Capability::Inspect,
            target: Target::Surface("s1".into()),
            generation: 1,
        },
    };
    let plan = Plan {
        op: key.op,
        request_id: key.request_id.into(),
        dry_run: effective_dry_run(true, request_dry_run),
        target_ref: None,
        pending_dependent_checks: pending_dependent_checks(&req.command),
        observation: Some(obs_plan),
    };
    let mut history = History::new();
    history.reserve(&key).expect("reserve");
    let reply = settle(
        &mut history,
        &plan,
        |_| panic!("dry_run must never deliver"),
        |_| Ok(json!({"scope": "s1", "items": []})),
    )
    .expect("settle");
    assert!(reply.ok);
    assert_eq!(
        Value::Object(reply.fields),
        json!({
            "request_id": "seq-1",
            "status": "rehearsed",
            "delivered": false,
            "would_act": "sequence",
            "pending_dependent_checks": [1, 2],
            "observation": {"scope": "s1", "items": [], "phase": "current"}
        })
    );
}

#[test]
fn settle_errors_for_unreserved_finished_or_unknown_entries_without_delivering() {
    let mut history = History::new();
    let unreserved = sample_plan(Operation::UiAct, "missing", false);
    assert_eq!(
        settle(
            &mut history,
            &unreserved,
            |_| panic!("unreserved entry must not deliver"),
            |_| panic!("unreserved entry must not observe"),
        ),
        Err(ErrorCode::NotFound)
    );
    assert_eq!(
        settle(
            &mut history,
            &sample_plan(Operation::UiAct, "missing", true),
            |_| panic!("unreserved dry_run must not deliver"),
            |_| panic!("unreserved dry_run must not observe"),
        ),
        Err(ErrorCode::NotFound)
    );

    let (op1, id1, d1) = key_of(json!({
        "id": 1, "op": "ui.act", "request_id": "finished", "ref": "w1", "action": "click"
    }));
    let finished = sample_plan(Operation::UiAct, "finished", false);
    history.reserve(&as_key(&id1, op1, d1)).expect("reserve");
    assert!(
        settle(
            &mut history,
            &finished,
            |_| Ok((Status::Applied, true)),
            |_| unreachable!(),
        )
        .is_ok()
    );
    assert_eq!(
        settle(
            &mut history,
            &finished,
            |_| panic!("finished entry must not redeliver"),
            |_| panic!("finished entry must not reobserve"),
        ),
        Err(ErrorCode::RequestConflict)
    );

    let (op2, id2, d2) = key_of(json!({
        "id": 2, "op": "ui.act", "request_id": "unknown", "ref": "w1", "action": "click"
    }));
    let unknown = sample_plan(Operation::UiAct, "unknown", false);
    history.reserve(&as_key(&id2, op2, d2)).expect("reserve");
    assert!(
        settle(
            &mut history,
            &unknown,
            |_| Err(DeliveryError::Unknown(ErrorCode::Timeout)),
            |_| unreachable!(),
        )
        .is_ok()
    );
    assert_eq!(
        settle(
            &mut history,
            &unknown,
            |_| panic!("unknown entry must not redeliver"),
            |_| panic!("unknown entry must not reobserve"),
        ),
        Err(ErrorCode::RequestConflict)
    );
}

#[test]
fn audio_observe_after_ui_uses_audio_inspect_capability() {
    assert_eq!(
        [
            observe_capability(After::Ui, Capability::AudioSetMuted),
            observe_capability(After::Desktop, Capability::AudioSetMuted),
            observe_capability(After::Screenshot, Capability::SemanticAct),
            observe_capability(After::None, Capability::SemanticAct),
        ],
        [
            Some(Capability::AudioInspect),
            Some(Capability::Inspect),
            Some(Capability::Capture),
            None,
        ]
    );
}
