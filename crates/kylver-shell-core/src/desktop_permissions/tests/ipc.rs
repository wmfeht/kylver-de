// SPDX-License-Identifier: MIT

use kylver_luau::{ArgSchema, IpcReceiveRule};
use serde_json::json;

use crate::desktop_permissions::{
    DEFAULT_INBOUND_MIN_INTERVAL_MS, InboundAck, InboundCallRequest, InboundIpcRegistry,
    InboundRegistration, IpcPolicyError, MAX_INBOUND_PAYLOAD_BYTES, MAX_OUTBOUND_ERROR_BYTES,
    OutboundCall, OutboundIpcAdapter, PEER_AUTH_CHANNEL_NAME, PlacementInteractionState,
    ReplyProjection, project_outbound_reply,
};

fn units_rule() -> IpcReceiveRule {
    IpcReceiveRule {
        id: "set-units".to_owned(),
        action: "set-units".to_owned(),
        callers: vec![PEER_AUTH_CHANNEL_NAME.to_owned()],
        args: vec![ArgSchema::Enum {
            values: vec!["short".to_owned(), "long".to_owned()],
        }],
        reason: "Change uptime display units".to_owned(),
    }
}

fn inbound_call(endpoint: &str, args: Vec<&str>, now_ms: u64) -> InboundCallRequest {
    InboundCallRequest {
        endpoint: endpoint.to_owned(),
        action: "set-units".to_owned(),
        caller_channel: PEER_AUTH_CHANNEL_NAME.to_owned(),
        peer_authenticated: true,
        args: args.into_iter().map(str::to_owned).collect(),
        payload_bytes: 32,
        now_ms,
    }
}

#[test]
fn outbound_adapter_pins_canonical_owner_and_projects_reply() {
    let entry = OutboundIpcAdapter::validate_call(&OutboundCall {
        requested_target: "kylver.media",
        resolved_owner: "kylver.media",
        action: "play-pause",
        args: &[],
    })
    .expect("allowed");
    assert_eq!(
        OutboundIpcAdapter::validate_call(&OutboundCall {
            requested_target: "media",
            resolved_owner: "kylver.media",
            action: "play-pause",
            args: &[],
        })
        .err(),
        Some(IpcPolicyError::AliasRejected)
    );
    assert_eq!(
        OutboundIpcAdapter::validate_call(&OutboundCall {
            requested_target: "kylver.media",
            resolved_owner: "evil.ext",
            action: "play-pause",
            args: &[],
        })
        .err(),
        Some(IpcPolicyError::AliasRejected)
    );
    assert_eq!(
        OutboundIpcAdapter::validate_call(&OutboundCall {
            requested_target: "kylver.compositor",
            resolved_owner: "kylver.compositor",
            action: "exec",
            args: &[],
        })
        .err(),
        Some(IpcPolicyError::TargetNotAllowed)
    );
    let extra = [json!("extra")];
    assert_eq!(
        OutboundIpcAdapter::validate_call(&OutboundCall {
            requested_target: "kylver.media",
            resolved_owner: "kylver.media",
            action: "play-pause",
            args: &extra,
        })
        .err(),
        Some(IpcPolicyError::InvalidArgs)
    );

    let ok_reply = OutboundIpcAdapter::project_reply(
        entry,
        &json!({ "ok": true, "title": "Secret Song", "artist": "Private" }),
    );
    assert_eq!(ok_reply, json!({ "ok": true }));

    let long_err = "x".repeat(MAX_OUTBOUND_ERROR_BYTES + 40);
    let err_reply = project_outbound_reply(
        ReplyProjection::OkOrError,
        &json!({ "ok": false, "error": long_err, "player": "leak" }),
    );
    assert_eq!(err_reply["ok"], json!(false));
    assert!(err_reply.get("player").is_none());
    assert!(err_reply["error"].as_str().expect("error str").len() <= MAX_OUTBOUND_ERROR_BYTES);
}

fn registration(placement_id: &str, subscribed: bool, granted: bool) -> InboundRegistration<'_> {
    InboundRegistration {
        placement_id,
        rule: units_rule(),
        subscribed,
        granted,
    }
}

#[test]
fn inbound_registry_validates_registration_and_collisions() {
    let mut reg = InboundIpcRegistry::new(200);
    assert_eq!(
        InboundIpcRegistry::derive_endpoint("bad.id").err(),
        Some(IpcPolicyError::InvalidPlacementId)
    );
    assert_eq!(
        reg.register_action(registration("desk-1", false, true))
            .err(),
        Some(IpcPolicyError::NotAuthorized)
    );
    assert_eq!(
        reg.register_action(registration("desk-1", true, false))
            .err(),
        Some(IpcPolicyError::NotAuthorized)
    );
    let endpoint = reg
        .register_action(registration("desk-1", true, true))
        .expect("register");
    assert_eq!(endpoint, "desktop.desk-1");
    assert_eq!(
        reg.register_action(registration("desk-1", true, true))
            .err(),
        Some(IpcPolicyError::EndpointCollision)
    );
    reg.unregister_placement("desk-1");
    assert!(!reg.has_action("desk-1", "set-units"));
}

#[test]
fn inbound_registry_validates_auth_schema_rate_and_state() {
    let mut reg = InboundIpcRegistry::new(200);
    let endpoint = reg
        .register_action(registration("desk-1", true, true))
        .expect("register");

    assert_eq!(
        reg.submit(&inbound_call(&endpoint, vec!["short"], 1_000)),
        InboundAck::Accepted
    );
    assert_eq!(
        reg.submit(&inbound_call(&endpoint, vec!["short"], 1_100)),
        InboundAck::Denied {
            reason: IpcPolicyError::RateLimited
        }
    );
    assert_eq!(
        reg.submit(&inbound_call(&endpoint, vec!["invalid"], 2_000)),
        InboundAck::Denied {
            reason: IpcPolicyError::InvalidArgs
        }
    );

    let mut unauth = inbound_call(&endpoint, vec!["long"], 2_000);
    unauth.peer_authenticated = false;
    assert_eq!(
        reg.submit(&unauth),
        InboundAck::Denied {
            reason: IpcPolicyError::CallerDenied
        }
    );

    let mut huge = inbound_call(&endpoint, vec!["long"], 2_000);
    huge.payload_bytes = MAX_INBOUND_PAYLOAD_BYTES + 1;
    assert_eq!(
        reg.submit(&huge),
        InboundAck::Denied {
            reason: IpcPolicyError::MessageTooLarge
        }
    );

    for blocked in [
        PlacementInteractionState::Parked,
        PlacementInteractionState::Locked,
        PlacementInteractionState::Editing,
    ] {
        reg.set_placement_state("desk-1", blocked);
        assert_eq!(
            reg.submit(&inbound_call(&endpoint, vec!["long"], 3_000)),
            InboundAck::Denied {
                reason: IpcPolicyError::StateBlocked
            }
        );
    }

    reg.set_placement_state("desk-1", PlacementInteractionState::Active);
    assert_eq!(
        reg.submit(&inbound_call(&endpoint, vec!["long"], 4_000)),
        InboundAck::Accepted
    );
}

#[test]
fn inbound_registry_default_enforces_rate_limit() {
    let mut reg = InboundIpcRegistry::default();
    let endpoint = reg
        .register_action(registration("desk-1", true, true))
        .expect("register");
    assert_eq!(
        reg.submit(&inbound_call(&endpoint, vec!["short"], 1_000)),
        InboundAck::Accepted
    );
    assert_eq!(
        reg.submit(&inbound_call(
            &endpoint,
            vec!["short"],
            1_000 + DEFAULT_INBOUND_MIN_INTERVAL_MS - 1
        )),
        InboundAck::Denied {
            reason: IpcPolicyError::RateLimited
        }
    );
    assert_eq!(
        reg.submit(&inbound_call(
            &endpoint,
            vec!["short"],
            1_000 + DEFAULT_INBOUND_MIN_INTERVAL_MS
        )),
        InboundAck::Accepted
    );
}
