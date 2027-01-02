// SPDX-License-Identifier: MIT

use crate::desktop_permissions::{
    AuditOutcome, DispatchProvenance, DispatchRequest, DispatchResultMeta, DispatchTrigger,
    GrantDecision, PolicyConfig, PolicyEnforcer, PolicyError, TimerTokenParams,
};

fn base_req(placement: &str, generation: u64, effect_key: &str) -> DispatchRequest {
    DispatchRequest {
        placement_id: placement.to_owned(),
        package_id: "local.desk-status".to_owned(),
        generation,
        rule_id: "play-pause".to_owned(),
        effect_key: effect_key.to_owned(),
        node_key: Some("play-btn".to_owned()),
        timer_revision: None,
        trigger: DispatchTrigger::Activate,
        min_interval_ms: 250,
        grant_decision: GrantDecision::Granted,
        grant_revision: 3,
    }
}

fn timer_req(generation: u64) -> DispatchRequest {
    DispatchRequest {
        rule_id: "uptime".to_owned(),
        node_key: None,
        timer_revision: Some(7),
        trigger: DispatchTrigger::Timer {
            timer_key: "refresh".to_owned(),
        },
        min_interval_ms: 60_000,
        grant_revision: 4,
        ..base_req("p1", generation, "sample")
    }
}

#[test]
fn rejects_forged_and_mismatched_provenance_and_allows_single_use_tokens() {
    let mut enforcer = PolicyEnforcer::default();
    enforcer.activate_placement("p1", 1);

    let act_req = base_req("p1", 1, "transport");
    for forged in [
        DispatchProvenance::FrameTick,
        DispatchProvenance::IpcSender,
        DispatchProvenance::Completion,
        DispatchProvenance::Preview,
        DispatchProvenance::ForgedTag,
    ] {
        assert_eq!(
            enforcer.authorize_dispatch(&act_req, forged, 1_000).err(),
            Some(PolicyError::InvalidProvenance)
        );
    }

    let wrong_timer = enforcer
        .issue_timer_token(TimerTokenParams {
            placement_id: "p1",
            generation: 1,
            timer_key: "refresh",
            revision: 7,
        })
        .expect("timer token");
    assert_eq!(
        enforcer
            .authorize_dispatch(&act_req, DispatchProvenance::Timer(wrong_timer), 1_000)
            .err(),
        Some(PolicyError::InvalidProvenance)
    );

    let tok = enforcer
        .issue_activation_token("p1", 1, "play-btn")
        .expect("activation token");
    let ticket = enforcer
        .authorize_dispatch(&act_req, DispatchProvenance::Activation(tok), 1_000)
        .expect("authorized");
    assert!(!ticket.is_cancelled());

    let tok2 = enforcer
        .issue_activation_token("p1", 1, "play-btn")
        .expect("tok2");
    assert_eq!(
        enforcer
            .authorize_dispatch(
                &base_req("p1", 1, "transport"),
                DispatchProvenance::Activation(tok2),
                1_050
            )
            .err(),
        Some(PolicyError::Busy)
    );

    let meta = DispatchResultMeta {
        current_grant_revision: 3,
        outcome: AuditOutcome::Succeeded,
        now_ms: 1_050,
        timing_ms: 50,
        byte_count: 12,
    };
    assert!(enforcer.accept_result(&ticket, meta));
    assert!(!enforcer.accept_result(
        &ticket,
        DispatchResultMeta {
            now_ms: 1_060,
            timing_ms: 60,
            ..meta
        }
    ));
}

fn result_meta(rev: u64, now_ms: u64, timing_ms: u64, byte_count: usize) -> DispatchResultMeta {
    DispatchResultMeta {
        current_grant_revision: rev,
        outcome: AuditOutcome::Succeeded,
        now_ms,
        timing_ms,
        byte_count,
    }
}

fn issue_timer(enforcer: &mut PolicyEnforcer, params: TimerTokenParams<'_>) -> DispatchProvenance {
    DispatchProvenance::Timer(enforcer.issue_timer_token(params).expect("timer token"))
}

fn p1_timer(generation: u64, timer_key: &'static str, revision: u64) -> TimerTokenParams<'static> {
    TimerTokenParams {
        placement_id: "p1",
        generation,
        timer_key,
        revision,
    }
}

#[test]
fn timer_token_checks_key_and_revision_and_preserves_cooldown_across_reload() {
    let mut enforcer = PolicyEnforcer::default();
    enforcer.activate_placement("p1", 1);

    let bad_rev = issue_timer(&mut enforcer, p1_timer(1, "refresh", 6));
    assert_eq!(
        enforcer
            .authorize_dispatch(&timer_req(1), bad_rev, 100_000)
            .err(),
        Some(PolicyError::InvalidProvenance)
    );
    let bad_key = issue_timer(&mut enforcer, p1_timer(1, "other", 7));
    assert_eq!(
        enforcer
            .authorize_dispatch(&timer_req(1), bad_key, 100_000)
            .err(),
        Some(PolicyError::InvalidProvenance)
    );

    let ok_tok = issue_timer(&mut enforcer, p1_timer(1, "refresh", 7));
    let ticket = enforcer
        .authorize_dispatch(&timer_req(1), ok_tok, 100_000)
        .expect("allowed");
    assert!(enforcer.accept_result(&ticket, result_meta(4, 100_050, 50, 24)));

    let missing_rev_req = DispatchRequest {
        timer_revision: None,
        ..timer_req(1)
    };
    let missing_rev_tok = issue_timer(&mut enforcer, p1_timer(1, "refresh", 7));
    assert_eq!(
        enforcer
            .authorize_dispatch(&missing_rev_req, missing_rev_tok, 110_000)
            .err(),
        Some(PolicyError::InvalidProvenance)
    );

    enforcer.replace_placement("p1", 2);
    let after_reload = issue_timer(&mut enforcer, p1_timer(2, "refresh", 7));
    assert_eq!(
        enforcer
            .authorize_dispatch(&timer_req(2), after_reload, 120_000)
            .err(),
        Some(PolicyError::Cooldown)
    );
}

#[test]
fn lifecycle_transitions_prune_pending_tokens_and_prevent_resurrection() {
    let mut enforcer = PolicyEnforcer::default();
    enforcer.activate_placement("p1", 1);
    let stale_act = enforcer
        .issue_activation_token("p1", 1, "play-btn")
        .expect("act");
    let stale_timer = issue_timer(&mut enforcer, p1_timer(1, "refresh", 7));
    assert_eq!(enforcer.pending_token_counts(), (1, 1));

    enforcer.disable_placement("p1");
    assert_eq!(enforcer.pending_token_counts(), (0, 0));

    enforcer.activate_placement("p1", 1);
    assert_eq!(
        enforcer
            .authorize_dispatch(
                &base_req("p1", 1, "k1"),
                DispatchProvenance::Activation(stale_act),
                1_000
            )
            .err(),
        Some(PolicyError::InvalidProvenance)
    );
    assert_eq!(
        enforcer
            .authorize_dispatch(&timer_req(1), stale_timer, 1_000)
            .err(),
        Some(PolicyError::InvalidProvenance)
    );

    let _ = enforcer.issue_activation_token("p1", 1, "play-btn");
    let _ = issue_timer(&mut enforcer, p1_timer(1, "refresh", 7));
    enforcer.replace_placement("p1", 2);
    assert_eq!(enforcer.pending_token_counts(), (0, 0));

    let _ = enforcer.issue_activation_token("p1", 2, "play-btn");
    enforcer.remove_placement("p1");
    assert_eq!(enforcer.pending_token_counts(), (0, 0));
}

#[test]
fn cancellation_and_quotas_and_redacted_audit_ring_buffer() {
    let mut enforcer = PolicyEnforcer::new(PolicyConfig {
        max_in_flight_per_instance: 2,
        max_in_flight_per_package: 2,
        audit_capacity: 3,
    });
    for pid in ["p1", "p2", "p3"] {
        enforcer.activate_placement(pid, 1);
    }

    let tok1 = enforcer
        .issue_activation_token("p1", 1, "play-btn")
        .expect("tok1");
    let t1 = enforcer
        .authorize_dispatch(
            &base_req("p1", 1, "k1"),
            DispatchProvenance::Activation(tok1),
            1_000,
        )
        .expect("t1");
    let tok2 = enforcer
        .issue_activation_token("p2", 1, "play-btn")
        .expect("tok2");
    let t2 = enforcer
        .authorize_dispatch(
            &base_req("p2", 1, "k2"),
            DispatchProvenance::Activation(tok2),
            1_000,
        )
        .expect("t2");
    let tok3 = enforcer
        .issue_activation_token("p3", 1, "play-btn")
        .expect("tok3");
    assert_eq!(
        enforcer
            .authorize_dispatch(
                &base_req("p3", 1, "k3"),
                DispatchProvenance::Activation(tok3),
                1_000
            )
            .err(),
        Some(PolicyError::QuotaExceeded)
    );

    enforcer.revoke_rule("p1", "play-pause");
    assert!(t1.is_cancelled());
    assert!(!enforcer.accept_result(&t1, result_meta(3, 1_100, 100, 64)));

    enforcer.set_locked(true);
    assert!(t2.is_cancelled());
    assert!(!enforcer.accept_result(&t2, result_meta(3, 1_200, 200, 64)));

    assert_eq!(enforcer.audit_log().len(), 3);
    assert_eq!(
        enforcer
            .audit_log()
            .entries()
            .back()
            .expect("entry")
            .outcome,
        AuditOutcome::LateResultDropped
    );
    let formatted = format!("{:?}", enforcer.audit_log().entries());
    assert!(!formatted.contains("stdout"));
    assert!(!formatted.contains("secret"));
}
