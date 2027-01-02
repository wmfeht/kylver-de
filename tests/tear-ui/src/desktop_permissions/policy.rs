// SPDX-License-Identifier: MIT

use kylver_shell_core::desktop_permissions::{
    AuditOutcome, DispatchProvenance, DispatchRequest, DispatchResultMeta, DispatchTicket,
    DispatchTrigger, GrantDecision, PolicyConfig, PolicyEnforcer, PolicyError, TimerTokenParams,
};

use super::{
    CheckResult, DesktopPermissionsAction, DesktopPermissionsApp, EFFECT_KEYS, MAX_INST_IN_FLIGHT,
    MAX_PKG_IN_FLIGHT, NODE_KEYS, PACKAGE_ID, PLACEMENTS, RULES, TIMER_KEYS, TrackedTicket, ensure,
    fail, pick,
};

struct DispatchSpec {
    pid: &'static str,
    rule_id: &'static str,
    effect_key: &'static str,
    node_key: Option<&'static str>,
    timer: Option<(&'static str, u64)>,
    advance_ms: u64,
    min_interval_ms: u64,
}

struct ReqTemplate<'a> {
    pid: &'a str,
    generation: u64,
    effect_key: &'a str,
    rule_id: &'a str,
    node_key: Option<&'a str>,
    timer: Option<(&'a str, Option<u64>)>,
    min_interval_ms: u64,
}

fn build_request(
    template: ReqTemplate<'_>,
    decision: GrantDecision,
    grant_rev: u64,
) -> DispatchRequest {
    let (trigger, timer_revision) = match template.timer {
        Some((tk, rev)) => (
            DispatchTrigger::Timer {
                timer_key: tk.to_owned(),
            },
            rev,
        ),
        None => (DispatchTrigger::Activate, None),
    };
    DispatchRequest {
        placement_id: template.pid.to_owned(),
        package_id: PACKAGE_ID.to_owned(),
        generation: template.generation,
        rule_id: template.rule_id.to_owned(),
        effect_key: template.effect_key.to_owned(),
        node_key: template.node_key.map(str::to_owned),
        timer_revision,
        trigger,
        min_interval_ms: template.min_interval_ms,
        grant_decision: decision,
        grant_revision: grant_rev,
    }
}

fn current_grant(app: &DesktopPermissionsApp, pid: &str, rule: &str) -> (GrantDecision, u64) {
    match app.shadow_grants.get(&(pid.to_owned(), rule.to_owned())) {
        Some(entry) => (entry.decision, entry.rev),
        None => (GrantDecision::Pending, 0),
    }
}

fn cancel_matching(app: &mut DesktopPermissionsApp, pred: impl Fn(&str, &str) -> bool) {
    app.in_flight
        .retain(|(pid, _), (_, rule, _)| !pred(pid, rule));
    for tracked in &mut app.tickets {
        if pred(&tracked.ticket.placement_id, &tracked.ticket.rule_id) {
            tracked.expected_live = false;
        }
    }
}

fn check_rate_and_quota(app: &DesktopPermissionsApp, req: &DispatchRequest) -> Option<PolicyError> {
    let slot = (req.placement_id.clone(), req.effect_key.clone());
    if app.in_flight.contains_key(&slot) {
        return Some(PolicyError::Busy);
    }
    let rule_key = (req.placement_id.clone(), req.rule_id.clone());
    if let Some(&last_ms) = app.cooldowns.get(&rule_key)
        && app.now_ms < last_ms.saturating_add(req.min_interval_ms)
    {
        return Some(PolicyError::Cooldown);
    }
    let inst_count = app
        .in_flight
        .keys()
        .filter(|(pid, _)| pid == &req.placement_id)
        .count();
    let over_quota = inst_count >= MAX_INST_IN_FLIGHT || app.in_flight.len() >= MAX_PKG_IN_FLIGHT;
    over_quota.then_some(PolicyError::QuotaExceeded)
}

fn expected_dispatch_error(
    app: &DesktopPermissionsApp,
    req: &DispatchRequest,
) -> Option<PolicyError> {
    if app.locked {
        return Some(PolicyError::Locked);
    }
    if app.active_gens.get(&req.placement_id) != Some(&req.generation) {
        return Some(PolicyError::StaleGeneration);
    }
    if req.grant_decision != GrantDecision::Granted {
        return Some(PolicyError::Denied);
    }
    check_rate_and_quota(app, req)
}

fn record_ticket(app: &mut DesktopPermissionsApp, req: &DispatchRequest, ticket: DispatchTicket) {
    app.cooldowns
        .insert((req.placement_id.clone(), req.rule_id.clone()), app.now_ms);
    app.in_flight.insert(
        (req.placement_id.clone(), req.effect_key.clone()),
        (ticket.ticket_id, req.rule_id.clone(), req.grant_revision),
    );
    app.tickets.push(TrackedTicket {
        ticket,
        expected_live: true,
        delivered: false,
    });
    if app.tickets.len() > 24 {
        app.tickets.remove(0);
    }
}

pub(crate) fn apply(
    app: &mut DesktopPermissionsApp,
    action: DesktopPermissionsAction,
) -> CheckResult {
    use DesktopPermissionsAction::*;
    match action {
        PolicyActivate {
            placement,
            gen_delta,
        } => activate(app, pick(PLACEMENTS, placement), gen_delta),
        PolicyDisable { placement } => disable(app, pick(PLACEMENTS, placement)),
        PolicyRemove { placement } => remove(app, pick(PLACEMENTS, placement)),
        PolicySetLocked { locked } => set_locked(app, locked),
        PolicyRevokeRule { placement, rule } => {
            revoke_rule(app, pick(PLACEMENTS, placement), pick(RULES, rule))
        }
        PolicyDispatchActivate {
            placement,
            rule,
            effect,
            node,
            advance_ms,
            min_interval_ms,
        } => dispatch_spec(
            app,
            DispatchSpec {
                pid: pick(PLACEMENTS, placement),
                rule_id: pick(RULES, rule),
                effect_key: pick(EFFECT_KEYS, effect),
                node_key: Some(pick(NODE_KEYS, node)),
                timer: None,
                advance_ms,
                min_interval_ms,
            },
        ),
        PolicyDispatchTimer {
            placement,
            rule,
            effect,
            timer_key,
            rev,
            advance_ms,
            min_interval_ms,
        } => dispatch_spec(
            app,
            DispatchSpec {
                pid: pick(PLACEMENTS, placement),
                rule_id: pick(RULES, rule),
                effect_key: pick(EFFECT_KEYS, effect),
                node_key: None,
                timer: Some((pick(TIMER_KEYS, timer_key), rev)),
                advance_ms,
                min_interval_ms,
            },
        ),
        PolicyBadProvenance { placement } => check_bad_provenance(pick(PLACEMENTS, placement)),
        PolicyDeliverTicket {
            slot,
            use_stale_rev,
        } => deliver_ticket(app, slot, use_stale_rev),
        PolicyQuotaAndCooldown => check_quota_and_cooldown(),
        _ => fail("policy-unknown-action", "unexpected action in policy"),
    }
}

fn activate(app: &mut DesktopPermissionsApp, pid: &str, gen_delta: u8) -> CheckResult {
    let next_gen = app
        .active_gens
        .get(pid)
        .copied()
        .unwrap_or(0)
        .saturating_add(u64::from(gen_delta.max(1)));
    app.policy.activate_placement(pid, next_gen);
    app.active_gens.insert(pid.to_owned(), next_gen);
    cancel_matching(app, |p, _| p == pid);
    Ok(())
}

fn disable(app: &mut DesktopPermissionsApp, pid: &str) -> CheckResult {
    app.policy.disable_placement(pid);
    app.active_gens.remove(pid);
    cancel_matching(app, |p, _| p == pid);
    Ok(())
}

fn remove(app: &mut DesktopPermissionsApp, pid: &str) -> CheckResult {
    app.policy.remove_placement(pid);
    app.active_gens.remove(pid);
    app.cooldowns.retain(|(p, _), _| p != pid);
    cancel_matching(app, |p, _| p == pid);
    Ok(())
}

fn set_locked(app: &mut DesktopPermissionsApp, locked: bool) -> CheckResult {
    app.policy.set_locked(locked);
    app.locked = locked;
    if locked {
        cancel_matching(app, |_, _| true);
    }
    Ok(())
}

fn revoke_rule(app: &mut DesktopPermissionsApp, pid: &str, rid: &str) -> CheckResult {
    app.policy.revoke_rule(pid, rid);
    cancel_matching(app, |p, r| p == pid && r == rid);
    Ok(())
}

fn issue_provenance(
    policy: &mut PolicyEnforcer,
    spec: &DispatchSpec,
    generation: u64,
) -> Option<DispatchProvenance> {
    if let Some((timer_key, revision)) = spec.timer {
        let params = TimerTokenParams {
            placement_id: spec.pid,
            generation,
            timer_key,
            revision,
        };
        return policy
            .issue_timer_token(params)
            .map(DispatchProvenance::Timer);
    }
    let node_key = spec.node_key.unwrap_or("play-btn");
    policy
        .issue_activation_token(spec.pid, generation, node_key)
        .map(DispatchProvenance::Activation)
}

fn dispatch_spec(app: &mut DesktopPermissionsApp, spec: DispatchSpec) -> CheckResult {
    app.now_ms = app.now_ms.saturating_add(spec.advance_ms);
    let generation = app.active_gens.get(spec.pid).copied().unwrap_or(1);
    let (decision, grant_rev) = current_grant(app, spec.pid, spec.rule_id);
    let template = ReqTemplate {
        pid: spec.pid,
        generation,
        effect_key: spec.effect_key,
        rule_id: spec.rule_id,
        node_key: spec.node_key,
        timer: spec.timer.map(|(tk, rev)| (tk, Some(rev))),
        min_interval_ms: spec.min_interval_ms,
    };
    let req = build_request(template, decision, grant_rev);
    let expected = expected_dispatch_error(app, &req);
    let Some(prov) = issue_provenance(&mut app.policy, &spec, generation) else {
        return ensure(
            matches!(
                expected,
                Some(PolicyError::Locked | PolicyError::StaleGeneration)
            ),
            "policy-issue-none",
            format!(
                "refused token unexpectedly for ({}, gen={generation})",
                spec.pid
            ),
        );
    };
    let res = app.policy.authorize_dispatch(&req, prov, app.now_ms);
    match (res, expected) {
        (Ok(ticket), None) => {
            record_ticket(app, &req, ticket);
            Ok(())
        }
        (Err(got), Some(exp)) if got == exp => Ok(()),
        (got, exp) => fail(
            "policy-dispatch-mismatch",
            format!("got {:?}, expected {exp:?}", got.err()),
        ),
    }
}

fn is_expected_live(
    app: &DesktopPermissionsApp,
    tracked: &TrackedTicket,
    current_rev: u64,
) -> bool {
    let ticket = &tracked.ticket;
    let slot_matches = app
        .in_flight
        .get(&(ticket.placement_id.clone(), ticket.effect_key.clone()))
        .is_some_and(|(id, _, rev)| *id == ticket.ticket_id && *rev == current_rev);
    let active_matches = app.active_gens.get(&ticket.placement_id) == Some(&ticket.generation);
    !app.locked
        && tracked.expected_live
        && !tracked.delivered
        && !ticket.is_cancelled()
        && ticket.grant_revision == current_rev
        && active_matches
        && slot_matches
}

fn deliver_ticket(
    app: &mut DesktopPermissionsApp,
    slot: usize,
    use_stale_rev: bool,
) -> CheckResult {
    if app.tickets.is_empty() {
        return Ok(());
    }
    let idx = slot % app.tickets.len();
    let tracked = app.tickets[idx].clone();
    let ticket = &tracked.ticket;
    let current_rev = if use_stale_rev {
        ticket.grant_revision.saturating_add(99)
    } else {
        current_grant(app, &ticket.placement_id, &ticket.rule_id).1
    };
    let expected = is_expected_live(app, &tracked, current_rev);
    let meta = DispatchResultMeta {
        current_grant_revision: current_rev,
        outcome: AuditOutcome::Succeeded,
        now_ms: app.now_ms,
        timing_ms: 12,
        byte_count: 16,
    };
    let accepted = app.policy.accept_result(ticket, meta);
    let key = (ticket.placement_id.clone(), ticket.effect_key.clone());
    if app
        .in_flight
        .get(&key)
        .is_some_and(|(id, _, _)| *id == ticket.ticket_id)
    {
        app.in_flight.remove(&key);
    }
    app.tickets[idx].delivered = true;
    app.tickets[idx].expected_live = false;
    ensure(
        accepted == expected,
        "policy-accept-result-match",
        format!("accept_result got {accepted}, expected {expected}"),
    )
}

fn sample_act(pid: &str, generation: u64, node: &str, effect: &str) -> DispatchRequest {
    let tpl = ReqTemplate {
        pid,
        generation,
        effect_key: effect,
        rule_id: "play-pause",
        node_key: Some(node),
        timer: None,
        min_interval_ms: 250,
    };
    build_request(tpl, GrantDecision::Granted, 1)
}

fn sample_timer(pid: &str, effect: &str, rev: Option<u64>) -> DispatchRequest {
    let tpl = ReqTemplate {
        pid,
        generation: 1,
        effect_key: effect,
        rule_id: "uptime",
        node_key: None,
        timer: Some(("refresh", rev)),
        min_interval_ms: 1_000,
    };
    build_request(tpl, GrantDecision::Granted, 1)
}

fn reject_provenance(
    enforcer: &mut PolicyEnforcer,
    req: &DispatchRequest,
    prov: DispatchProvenance,
    tag: &str,
) -> CheckResult {
    ensure(
        enforcer.authorize_dispatch(req, prov, 1_000).err() == Some(PolicyError::InvalidProvenance),
        tag,
        "invalid provenance was accepted",
    )
}

fn check_bad_provenance(pid: &str) -> CheckResult {
    let mut enforcer = PolicyEnforcer::default();
    let other = "other-placement";
    enforcer.activate_placement(pid, 1);
    enforcer.activate_placement(other, 1);
    let base = sample_act(pid, 1, "play-btn", "k1");

    for forged in [
        DispatchProvenance::FrameTick,
        DispatchProvenance::IpcSender,
        DispatchProvenance::Completion,
        DispatchProvenance::Preview,
        DispatchProvenance::ForgedTag,
    ] {
        reject_provenance(&mut enforcer, &base, forged, "policy-forged-provenance")?;
    }
    check_crossed_and_revived_tokens(&mut enforcer, pid, other)
}

fn check_crossed_and_revived_tokens(
    enforcer: &mut PolicyEnforcer,
    pid: &str,
    other: &str,
) -> CheckResult {
    let wrong_node = enforcer.issue_activation_token(pid, 1, "play-btn").unwrap();
    reject_provenance(
        enforcer,
        &sample_act(pid, 1, "other-btn", "k1"),
        DispatchProvenance::Activation(wrong_node),
        "policy-cross-node",
    )?;
    let cross_pid = enforcer
        .issue_activation_token(other, 1, "play-btn")
        .unwrap();
    reject_provenance(
        enforcer,
        &sample_act(pid, 1, "play-btn", "k1"),
        DispatchProvenance::Activation(cross_pid),
        "policy-cross-placement",
    )?;
    let params = TimerTokenParams {
        placement_id: pid,
        generation: 1,
        timer_key: "refresh",
        revision: 7,
    };
    let no_rev = enforcer.issue_timer_token(params).unwrap();
    reject_provenance(
        enforcer,
        &sample_timer(pid, "t1", None),
        DispatchProvenance::Timer(no_rev),
        "policy-timer-none-rev",
    )?;
    let stale = enforcer.issue_activation_token(pid, 1, "play-btn").unwrap();
    enforcer.disable_placement(pid);
    enforcer.activate_placement(pid, 1);
    reject_provenance(
        enforcer,
        &sample_act(pid, 1, "play-btn", "k2"),
        DispatchProvenance::Activation(stale),
        "policy-no-resurrection-disable",
    )?;
    check_timer_and_lifecycle_mismatches(enforcer, pid)
}

fn check_timer_and_lifecycle_mismatches(enforcer: &mut PolicyEnforcer, pid: &str) -> CheckResult {
    let cross_gen = enforcer.issue_activation_token(pid, 1, "play-btn").unwrap();
    enforcer.replace_placement(pid, 2);
    reject_provenance(
        enforcer,
        &sample_act(pid, 2, "play-btn", "k3"),
        DispatchProvenance::Activation(cross_gen),
        "policy-cross-gen",
    )?;
    let removed = enforcer.issue_activation_token(pid, 2, "play-btn").unwrap();
    enforcer.remove_placement(pid);
    enforcer.activate_placement(pid, 1);
    reject_provenance(
        enforcer,
        &sample_act(pid, 1, "play-btn", "k4"),
        DispatchProvenance::Activation(removed),
        "policy-no-resurrection-remove",
    )?;
    for (tk, rev, tag) in [
        ("other-timer", 7, "policy-timer-bad-key"),
        ("refresh", 6, "policy-timer-bad-rev"),
    ] {
        let params = TimerTokenParams {
            placement_id: pid,
            generation: 1,
            timer_key: tk,
            revision: rev,
        };
        let tok = enforcer.issue_timer_token(params).unwrap();
        reject_provenance(
            enforcer,
            &sample_timer(pid, "t2", Some(7)),
            DispatchProvenance::Timer(tok),
            tag,
        )?;
    }
    let bad_gen_tok = enforcer
        .issue_timer_token(TimerTokenParams {
            placement_id: pid,
            generation: 1,
            timer_key: "refresh",
            revision: 7,
        })
        .unwrap();
    enforcer.replace_placement(pid, 2);
    let gen2_req = DispatchRequest {
        generation: 2,
        ..sample_timer(pid, "t3", Some(7))
    };
    reject_provenance(
        enforcer,
        &gen2_req,
        DispatchProvenance::Timer(bad_gen_tok),
        "policy-timer-bad-gen",
    )
}

fn authorize_ok(
    enforcer: &mut PolicyEnforcer,
    req: &DispatchRequest,
    now_ms: u64,
) -> Result<DispatchTicket, (String, String)> {
    let tok = enforcer
        .issue_activation_token(&req.placement_id, req.generation, "play-btn")
        .ok_or_else(|| ("policy-tok-missing".to_owned(), "missing token".to_owned()))?;
    enforcer
        .authorize_dispatch(req, DispatchProvenance::Activation(tok), now_ms)
        .map_err(|e| ("policy-auth-ok".to_owned(), format!("{e}")))
}

fn check_quota_and_cooldown() -> CheckResult {
    let cfg = PolicyConfig {
        max_in_flight_per_instance: 2,
        max_in_flight_per_package: 2,
        audit_capacity: 8,
    };
    let mut enforcer = PolicyEnforcer::new(cfg);
    for pid in ["q1", "q2", "q3"] {
        enforcer.activate_placement(pid, 1);
    }
    let t1 = authorize_ok(
        &mut enforcer,
        &sample_act("q1", 1, "play-btn", "same"),
        1_000,
    )?;
    let busy_tok = enforcer
        .issue_activation_token("q1", 1, "play-btn")
        .unwrap();
    let busy_err = enforcer
        .authorize_dispatch(
            &sample_act("q1", 1, "play-btn", "same"),
            DispatchProvenance::Activation(busy_tok),
            1_300,
        )
        .err();
    ensure(
        busy_err == Some(PolicyError::Busy),
        "policy-busy",
        "expected Busy",
    )?;
    let _t2 = authorize_ok(
        &mut enforcer,
        &sample_act("q2", 1, "play-btn", "other"),
        1_300,
    )?;
    let q3_tok = enforcer
        .issue_activation_token("q3", 1, "play-btn")
        .unwrap();
    let q3_err = enforcer
        .authorize_dispatch(
            &sample_act("q3", 1, "play-btn", "third"),
            DispatchProvenance::Activation(q3_tok),
            1_300,
        )
        .err();
    ensure(
        q3_err == Some(PolicyError::QuotaExceeded),
        "policy-pkg-quota",
        "expected QuotaExceeded",
    )?;
    check_cooldown_across_reload(&mut enforcer, &t1)
}

fn check_cooldown_across_reload(
    enforcer: &mut PolicyEnforcer,
    ticket: &DispatchTicket,
) -> CheckResult {
    let meta = DispatchResultMeta {
        current_grant_revision: 1,
        outcome: AuditOutcome::Succeeded,
        now_ms: 1_050,
        timing_ms: 50,
        byte_count: 8,
    };
    ensure(
        enforcer.accept_result(ticket, meta),
        "policy-accept-q1",
        "valid q1 result dropped",
    )?;
    enforcer.replace_placement("q1", 2);
    let cd_tok = enforcer
        .issue_activation_token("q1", 2, "play-btn")
        .unwrap();
    let err = enforcer
        .authorize_dispatch(
            &sample_act("q1", 2, "play-btn", "same"),
            DispatchProvenance::Activation(cd_tok),
            1_100,
        )
        .err();
    ensure(
        err == Some(PolicyError::Cooldown),
        "policy-cooldown-reload",
        "cooldown did not persist across replace/reload",
    )
}
