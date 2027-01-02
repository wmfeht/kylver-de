// SPDX-License-Identifier: MIT

use kylver_luau::{ArgSchema, IpcReceiveRule};
use kylver_shell_core::desktop_permissions::{
    InboundAck, InboundCallRequest, InboundIpcRegistry, InboundRegistration, IpcPolicyError,
    MAX_INBOUND_PAYLOAD_BYTES, MAX_OUTBOUND_ERROR_BYTES, OutboundAllowlistEntry, OutboundCall,
    OutboundIpcAdapter, PEER_AUTH_CHANNEL_NAME, PlacementInteractionState, ReplyProjection,
    project_outbound_reply,
};
use serde_json::{Value, json};

use super::{
    CheckResult, DesktopPermissionsAction, DesktopPermissionsApp, INBOUND_ACTIONS, INBOUND_ARGS,
    PLACEMENTS, ShadowInbound, ensure, fail, pick,
};

struct RegSpec {
    pid: &'static str,
    action: &'static str,
    subscribed: bool,
    granted: bool,
}

struct SubmitSpec {
    pid: &'static str,
    action: &'static str,
    caller_ok: bool,
    peer_auth: bool,
    arg: &'static str,
    payload_bytes: usize,
    advance_ms: u64,
}

fn state_from_u8(v: u8) -> PlacementInteractionState {
    match v % 4 {
        0 => PlacementInteractionState::Active,
        1 => PlacementInteractionState::Parked,
        2 => PlacementInteractionState::Locked,
        _ => PlacementInteractionState::Editing,
    }
}

fn units_rule(action: &str) -> IpcReceiveRule {
    IpcReceiveRule {
        id: format!("rule-{action}"),
        action: action.to_owned(),
        callers: vec![PEER_AUTH_CHANNEL_NAME.to_owned()],
        args: vec![ArgSchema::Enum {
            values: vec!["short".to_owned(), "long".to_owned()],
        }],
        reason: "test".to_owned(),
    }
}

pub(crate) fn apply(
    app: &mut DesktopPermissionsApp,
    action: DesktopPermissionsAction,
) -> CheckResult {
    use DesktopPermissionsAction::*;
    match action {
        OutboundMatrix => check_outbound_matrix(),
        InboundRegister {
            placement,
            action,
            subscribed,
            granted,
        } => inbound_register(
            app,
            RegSpec {
                pid: pick(PLACEMENTS, placement),
                action: pick(INBOUND_ACTIONS, action),
                subscribed,
                granted,
            },
        ),
        InboundSetState { placement, state } => {
            set_state(app, pick(PLACEMENTS, placement), state_from_u8(state));
            Ok(())
        }
        InboundUnregister { placement } => {
            unregister(app, pick(PLACEMENTS, placement));
            Ok(())
        }
        InboundSubmit {
            placement,
            action,
            caller_ok,
            peer_auth,
            arg,
            payload_bytes,
            advance_ms,
        } => inbound_submit(
            app,
            SubmitSpec {
                pid: pick(PLACEMENTS, placement),
                action: pick(INBOUND_ACTIONS, action),
                caller_ok,
                peer_auth,
                arg: pick(INBOUND_ARGS, arg),
                payload_bytes,
                advance_ms,
            },
        ),
        InboundEdgeMatrix => check_inbound_edge_matrix(),
        _ => fail("ipc-unknown-action", "unexpected action in ipc"),
    }
}

fn set_state(app: &mut DesktopPermissionsApp, pid: &str, state: PlacementInteractionState) {
    app.inbound.set_placement_state(pid, state);
    if app.inbound_states.contains_key(pid) {
        app.inbound_states.insert(pid.to_owned(), state);
        for ((p, _), entry) in &mut app.shadow_inbound {
            if p == pid {
                entry.state = state;
            }
        }
    }
}

fn unregister(app: &mut DesktopPermissionsApp, pid: &str) {
    app.inbound.unregister_placement(pid);
    app.inbound_states.remove(pid);
    app.shadow_inbound.retain(|(p, _), _| p != pid);
}

fn inbound_register(app: &mut DesktopPermissionsApp, spec: RegSpec) -> CheckResult {
    let key = (spec.pid.to_owned(), spec.action.to_owned());
    let reg = InboundRegistration {
        placement_id: spec.pid,
        rule: units_rule(spec.action),
        subscribed: spec.subscribed,
        granted: spec.granted,
    };
    let res = app.inbound.register_action(reg);
    if !spec.subscribed || !spec.granted {
        return ensure(
            res.err() == Some(IpcPolicyError::NotAuthorized),
            "ipc-unauth-reg",
            "unsubscribed or ungranted action registered",
        );
    }
    if app.shadow_inbound.contains_key(&key) {
        return ensure(
            res.err() == Some(IpcPolicyError::EndpointCollision),
            "ipc-collision-reg",
            "duplicate action registration did not collide",
        );
    }
    let endpoint = res.map_err(|e| ("ipc-reg-ok".to_owned(), format!("{e}")))?;
    ensure(
        endpoint == format!("desktop.{}", spec.pid),
        "ipc-derive-endpoint",
        format!("unexpected endpoint {endpoint}"),
    )?;
    let state = *app
        .inbound_states
        .entry(spec.pid.to_owned())
        .or_insert(PlacementInteractionState::Active);
    app.shadow_inbound.insert(
        key,
        ShadowInbound {
            state,
            last_ms: None,
        },
    );
    Ok(())
}

fn inbound_submit(app: &mut DesktopPermissionsApp, spec: SubmitSpec) -> CheckResult {
    app.now_ms = app.now_ms.saturating_add(spec.advance_ms);
    let caller = if spec.caller_ok {
        PEER_AUTH_CHANNEL_NAME
    } else {
        "spoofed"
    };
    let req = InboundCallRequest {
        endpoint: format!("desktop.{}", spec.pid),
        action: spec.action.to_owned(),
        caller_channel: caller.to_owned(),
        peer_authenticated: spec.peer_auth,
        args: vec![spec.arg.to_owned()],
        payload_bytes: spec.payload_bytes,
        now_ms: app.now_ms,
    };
    let key = (spec.pid.to_owned(), spec.action.to_owned());
    let expected = expected_inbound_ack(app.shadow_inbound.get(&key), &req);
    let got = app.inbound.submit(&req);
    ensure(
        got == expected,
        "ipc-inbound-submit-match",
        format!("got {got:?}, expected {expected:?}"),
    )?;
    if got == InboundAck::Accepted
        && let Some(entry) = app.shadow_inbound.get_mut(&key)
    {
        entry.last_ms = Some(app.now_ms);
    }
    Ok(())
}

fn denied(reason: IpcPolicyError) -> InboundAck {
    InboundAck::Denied { reason }
}

fn check_caller_and_args(req: &InboundCallRequest) -> Option<InboundAck> {
    if !req.peer_authenticated || req.caller_channel != PEER_AUTH_CHANNEL_NAME {
        return Some(denied(IpcPolicyError::CallerDenied));
    }
    if !matches!(req.args.as_slice(), [a] if a == "short" || a == "long") {
        return Some(denied(IpcPolicyError::InvalidArgs));
    }
    None
}

fn expected_inbound_ack(entry: Option<&ShadowInbound>, req: &InboundCallRequest) -> InboundAck {
    if req.payload_bytes > MAX_INBOUND_PAYLOAD_BYTES {
        return denied(IpcPolicyError::MessageTooLarge);
    }
    let Some(entry) = entry else {
        return denied(IpcPolicyError::NotRegistered);
    };
    if entry.state != PlacementInteractionState::Active {
        return denied(IpcPolicyError::StateBlocked);
    }
    if let Some(err) = check_caller_and_args(req) {
        return err;
    }
    if let Some(last) = entry.last_ms
        && req.now_ms < last.saturating_add(100)
    {
        return denied(IpcPolicyError::RateLimited);
    }
    InboundAck::Accepted
}

pub(crate) fn check_shadow(app: &DesktopPermissionsApp) -> CheckResult {
    for pid in PLACEMENTS {
        for act in INBOUND_ACTIONS {
            let key = ((*pid).to_owned(), (*act).to_owned());
            let expected = app.shadow_inbound.contains_key(&key);
            ensure(
                app.inbound.has_action(pid, act) == expected,
                "ipc-shadow-sync",
                format!("registry drifted for ({pid}, {act})"),
            )?;
        }
    }
    Ok(())
}

fn check_outbound_matrix() -> CheckResult {
    let ok_call = OutboundCall {
        requested_target: "kylver.media",
        resolved_owner: "kylver.media",
        action: "play-pause",
        args: &[],
    };
    let entry = OutboundIpcAdapter::validate_call(&ok_call)
        .map_err(|e| ("ipc-outbound-ok".to_owned(), format!("{e}")))?;
    check_outbound_rejections(&ok_call)?;
    check_outbound_projections(entry)
}

fn check_outbound_rejections(ok_call: &OutboundCall<'_>) -> CheckResult {
    let alias_req = OutboundCall {
        requested_target: "media.alias",
        ..*ok_call
    };
    let alias_owner = OutboundCall {
        resolved_owner: "evil.media",
        ..*ok_call
    };
    let bad_action = OutboundCall {
        action: "seek",
        ..*ok_call
    };
    let extra = [json!("arg")];
    let bad_args = OutboundCall {
        args: &extra,
        ..*ok_call
    };
    for (call, exp, tag) in [
        (
            &alias_req,
            IpcPolicyError::AliasRejected,
            "ipc-alias-target",
        ),
        (
            &alias_owner,
            IpcPolicyError::AliasRejected,
            "ipc-alias-owner",
        ),
        (
            &bad_action,
            IpcPolicyError::TargetNotAllowed,
            "ipc-bad-action",
        ),
        (&bad_args, IpcPolicyError::InvalidArgs, "ipc-bad-args"),
    ] {
        ensure(
            OutboundIpcAdapter::validate_call(call).err() == Some(exp),
            tag,
            "outbound call validation mismatch",
        )?;
    }
    Ok(())
}

fn check_outbound_projections(entry: &OutboundAllowlistEntry) -> CheckResult {
    let ok_reply = OutboundIpcAdapter::project_reply(
        entry,
        &json!({ "ok": true, "title": "secret-track", "artist": "hidden" }),
    );
    ensure(
        ok_reply == json!({ "ok": true }),
        "ipc-outbound-strip-ok",
        format!("extra fields leaked: {ok_reply}"),
    )?;
    let long_err = format!("{}é", "x".repeat(MAX_OUTBOUND_ERROR_BYTES - 1));
    let err_reply = project_outbound_reply(
        ReplyProjection::OkOrError,
        &json!({ "ok": false, "error": long_err, "extra": "leak" }),
    );
    let err_str = err_reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let bounded = err_str.len() <= MAX_OUTBOUND_ERROR_BYTES
        && std::str::from_utf8(err_str.as_bytes()).is_ok();
    ensure(
        err_reply.get("ok") == Some(&json!(false)) && err_reply.get("extra").is_none() && bounded,
        "ipc-outbound-bounded-err",
        "error projection exceeded bound or leaked extra field",
    )
}

fn check_inbound_edge_matrix() -> CheckResult {
    for bad in ["", "a.b", "a/b", "a b", "desktop.p1", "é"] {
        ensure(
            InboundIpcRegistry::derive_endpoint(bad).err()
                == Some(IpcPolicyError::InvalidPlacementId),
            "ipc-invalid-placement-id",
            format!("accepted invalid placement id {bad:?}"),
        )?;
    }
    let mut reg = InboundIpcRegistry::default();
    let ep = reg
        .register_action(InboundRegistration {
            placement_id: "clock_1-a",
            rule: units_rule("set-units"),
            subscribed: true,
            granted: true,
        })
        .map_err(|e| ("ipc-edge-reg".to_owned(), format!("{e}")))?;
    ensure(
        ep == "desktop.clock_1-a",
        "ipc-edge-endpoint",
        format!("unexpected endpoint {ep}"),
    )?;
    check_blocked_states(&mut reg, &ep)?;
    check_payload_and_rate(&mut reg, &ep)
}

fn check_blocked_states(reg: &mut InboundIpcRegistry, ep: &str) -> CheckResult {
    for state in [
        PlacementInteractionState::Parked,
        PlacementInteractionState::Locked,
        PlacementInteractionState::Editing,
    ] {
        reg.set_placement_state("clock_1-a", state);
        let req = InboundCallRequest {
            endpoint: ep.to_owned(),
            action: "set-units".to_owned(),
            caller_channel: PEER_AUTH_CHANNEL_NAME.to_owned(),
            peer_authenticated: true,
            args: vec!["short".to_owned()],
            payload_bytes: 32,
            now_ms: 1_000,
        };
        ensure(
            reg.submit(&req) == denied(IpcPolicyError::StateBlocked),
            "ipc-edge-state-block",
            format!("state {state:?} failed to block inbound IPC"),
        )?;
    }
    Ok(())
}

fn check_payload_and_rate(reg: &mut InboundIpcRegistry, ep: &str) -> CheckResult {
    reg.set_placement_state("clock_1-a", PlacementInteractionState::Active);
    let base = InboundCallRequest {
        endpoint: ep.to_owned(),
        action: "set-units".to_owned(),
        caller_channel: PEER_AUTH_CHANNEL_NAME.to_owned(),
        peer_authenticated: true,
        args: vec!["short".to_owned()],
        payload_bytes: MAX_INBOUND_PAYLOAD_BYTES,
        now_ms: 2_000,
    };
    ensure(
        reg.submit(&base) == InboundAck::Accepted,
        "ipc-edge-max-payload",
        "exact max payload was rejected",
    )?;
    let too_fast = InboundCallRequest {
        now_ms: 2_050,
        ..base
    };
    ensure(
        reg.submit(&too_fast) == denied(IpcPolicyError::RateLimited),
        "ipc-edge-rate-limit",
        "default rate limit was not enforced",
    )
}
