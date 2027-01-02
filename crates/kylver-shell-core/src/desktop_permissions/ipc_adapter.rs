// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_luau::{ArgSchema, IpcReceiveRule};
use serde_json::{Value, json};
use thiserror::Error;

pub const MAX_INBOUND_PAYLOAD_BYTES: usize = 4_096;
pub const MAX_OUTBOUND_ERROR_BYTES: usize = 256;
pub const PEER_AUTH_CHANNEL_NAME: &str = "kylverctl";
pub const DEFAULT_INBOUND_MIN_INTERVAL_MS: u64 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundArgKind {
    String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyProjection {
    OkOrError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboundAllowlistEntry {
    pub canonical_owner: &'static str,
    pub action: &'static str,
    pub expected_args: &'static [OutboundArgKind],
    pub reply_projection: ReplyProjection,
}

pub const BUILTIN_OUTBOUND_ALLOWLIST: &[OutboundAllowlistEntry] = &[OutboundAllowlistEntry {
    canonical_owner: "kylver.media",
    action: "play-pause",
    expected_args: &[],
    reply_projection: ReplyProjection::OkOrError,
}];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IpcPolicyError {
    #[error("outbound IPC target or action is not allowlisted")]
    TargetNotAllowed,
    #[error("IPC alias redirection rejected")]
    AliasRejected,
    #[error("invalid IPC arguments")]
    InvalidArgs,
    #[error("invalid desktop placement id")]
    InvalidPlacementId,
    #[error("inbound IPC endpoint or action collision")]
    EndpointCollision,
    #[error("inbound IPC rule must be subscribed and granted")]
    NotAuthorized,
    #[error("caller is not peer-authenticated for this rule")]
    CallerDenied,
    #[error("inbound IPC message exceeds size limit")]
    MessageTooLarge,
    #[error("inbound IPC rate limit exceeded")]
    RateLimited,
    #[error("widget state blocks inbound IPC")]
    StateBlocked,
    #[error("inbound endpoint or action not registered")]
    NotRegistered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundCall<'a> {
    pub requested_target: &'a str,
    pub resolved_owner: &'a str,
    pub action: &'a str,
    pub args: &'a [Value],
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OutboundIpcAdapter;

impl OutboundIpcAdapter {
    #[must_use]
    pub fn lookup(target: &str, action: &str) -> Option<&'static OutboundAllowlistEntry> {
        BUILTIN_OUTBOUND_ALLOWLIST
            .iter()
            .find(|entry| entry.canonical_owner == target && entry.action == action)
    }

    pub fn validate_call(
        call: &OutboundCall<'_>,
    ) -> Result<&'static OutboundAllowlistEntry, IpcPolicyError> {
        let entry = Self::lookup(call.requested_target, call.action).ok_or_else(|| {
            if BUILTIN_OUTBOUND_ALLOWLIST
                .iter()
                .any(|e| e.canonical_owner == call.resolved_owner && e.action == call.action)
            {
                IpcPolicyError::AliasRejected
            } else {
                IpcPolicyError::TargetNotAllowed
            }
        })?;
        if call.resolved_owner != entry.canonical_owner {
            return Err(IpcPolicyError::AliasRejected);
        }
        if !args_match_expected(call.args, entry.expected_args) {
            return Err(IpcPolicyError::InvalidArgs);
        }
        Ok(entry)
    }

    #[must_use]
    pub fn project_reply(entry: &OutboundAllowlistEntry, raw: &Value) -> Value {
        project_outbound_reply(entry.reply_projection, raw)
    }
}

fn args_match_expected(args: &[Value], expected: &[OutboundArgKind]) -> bool {
    if args.len() != expected.len() {
        return false;
    }
    args.iter()
        .zip(expected.iter())
        .all(|(arg, kind)| match kind {
            OutboundArgKind::String => arg.is_string(),
        })
}

#[must_use]
pub fn project_outbound_reply(projection: ReplyProjection, raw: &Value) -> Value {
    match projection {
        ReplyProjection::OkOrError => {
            let ok = match raw {
                Value::Bool(b) => *b,
                Value::Object(map) => map.get("ok").and_then(Value::as_bool).unwrap_or(false),
                _ => false,
            };
            if ok {
                return json!({ "ok": true });
            }
            let err_text = raw
                .as_object()
                .and_then(|map| map.get("error"))
                .and_then(Value::as_str)
                .map(truncate_utf8_bounded)
                .unwrap_or_else(|| "ipc_failed".to_owned());
            json!({ "ok": false, "error": err_text })
        }
    }
}

fn truncate_utf8_bounded(text: &str) -> String {
    if text.len() <= MAX_OUTBOUND_ERROR_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_OUTBOUND_ERROR_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementInteractionState {
    Active,
    Parked,
    Locked,
    Editing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundAck {
    Accepted,
    Denied { reason: IpcPolicyError },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundCallRequest {
    pub endpoint: String,
    pub action: String,
    pub caller_channel: String,
    pub peer_authenticated: bool,
    pub args: Vec<String>,
    pub payload_bytes: usize,
    pub now_ms: u64,
}

struct RegisteredAction {
    rule: IpcReceiveRule,
    last_accepted_ms: Option<u64>,
}

struct RegisteredEndpoint {
    placement_id: String,
    state: PlacementInteractionState,
    actions: BTreeMap<String, RegisteredAction>,
}

pub struct InboundIpcRegistry {
    min_interval_ms: u64,
    endpoints: BTreeMap<String, RegisteredEndpoint>,
}

impl Default for InboundIpcRegistry {
    fn default() -> Self {
        Self::new(DEFAULT_INBOUND_MIN_INTERVAL_MS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundRegistration<'a> {
    pub placement_id: &'a str,
    pub rule: IpcReceiveRule,
    pub subscribed: bool,
    pub granted: bool,
}

impl InboundIpcRegistry {
    #[must_use]
    pub fn new(min_interval_ms: u64) -> Self {
        Self {
            min_interval_ms: min_interval_ms.max(1),
            endpoints: BTreeMap::new(),
        }
    }

    pub fn derive_endpoint(placement_id: &str) -> Result<String, IpcPolicyError> {
        let valid = !placement_id.is_empty()
            && placement_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
        if !valid {
            return Err(IpcPolicyError::InvalidPlacementId);
        }
        Ok(format!("desktop.{placement_id}"))
    }

    pub fn register_action(
        &mut self,
        reg: InboundRegistration<'_>,
    ) -> Result<String, IpcPolicyError> {
        if !reg.subscribed || !reg.granted {
            return Err(IpcPolicyError::NotAuthorized);
        }
        let endpoint = Self::derive_endpoint(reg.placement_id)?;
        let entry = self
            .endpoints
            .entry(endpoint.clone())
            .or_insert_with(|| RegisteredEndpoint {
                placement_id: reg.placement_id.to_owned(),
                state: PlacementInteractionState::Active,
                actions: BTreeMap::new(),
            });
        if entry.placement_id != reg.placement_id || entry.actions.contains_key(&reg.rule.action) {
            return Err(IpcPolicyError::EndpointCollision);
        }
        entry.actions.insert(
            reg.rule.action.clone(),
            RegisteredAction {
                rule: reg.rule,
                last_accepted_ms: None,
            },
        );
        Ok(endpoint)
    }

    pub fn set_placement_state(&mut self, placement_id: &str, state: PlacementInteractionState) {
        if let Ok(endpoint) = Self::derive_endpoint(placement_id)
            && let Some(entry) = self.endpoints.get_mut(&endpoint)
        {
            entry.state = state;
        }
    }

    pub fn unregister_placement(&mut self, placement_id: &str) {
        if let Ok(endpoint) = Self::derive_endpoint(placement_id) {
            self.endpoints.remove(&endpoint);
        }
    }

    pub fn unregister_rule(&mut self, placement_id: &str, rule_id: &str) {
        if let Ok(endpoint) = Self::derive_endpoint(placement_id)
            && let Some(entry) = self.endpoints.get_mut(&endpoint)
        {
            entry.actions.retain(|_, reg| reg.rule.id != rule_id);
        }
    }

    pub fn submit(&mut self, req: &InboundCallRequest) -> InboundAck {
        match self.validate_and_record(req) {
            Ok(()) => InboundAck::Accepted,
            Err(reason) => InboundAck::Denied { reason },
        }
    }

    fn validate_and_record(&mut self, req: &InboundCallRequest) -> Result<(), IpcPolicyError> {
        if req.payload_bytes > MAX_INBOUND_PAYLOAD_BYTES {
            return Err(IpcPolicyError::MessageTooLarge);
        }
        let entry = self
            .endpoints
            .get_mut(&req.endpoint)
            .ok_or(IpcPolicyError::NotRegistered)?;
        if entry.state != PlacementInteractionState::Active {
            return Err(IpcPolicyError::StateBlocked);
        }
        let registered = entry
            .actions
            .get_mut(&req.action)
            .ok_or(IpcPolicyError::NotRegistered)?;
        check_inbound_authorization(registered, req)?;
        check_inbound_rate_limit(registered, req.now_ms, self.min_interval_ms)?;
        registered.last_accepted_ms = Some(req.now_ms);
        Ok(())
    }

    #[must_use]
    pub fn has_action(&self, placement_id: &str, action: &str) -> bool {
        self.rule_id_for_action(placement_id, action).is_some()
    }

    #[must_use]
    pub fn rule_id_for_action(&self, placement_id: &str, action: &str) -> Option<&str> {
        Self::derive_endpoint(placement_id)
            .ok()
            .and_then(|ep| self.endpoints.get(&ep))
            .and_then(|entry| entry.actions.get(action))
            .map(|reg| reg.rule.id.as_str())
    }
}

fn check_inbound_authorization(
    registered: &RegisteredAction,
    req: &InboundCallRequest,
) -> Result<(), IpcPolicyError> {
    let caller_ok = req.peer_authenticated
        && req.caller_channel == PEER_AUTH_CHANNEL_NAME
        && registered
            .rule
            .callers
            .iter()
            .any(|c| c == &req.caller_channel);
    if !caller_ok {
        return Err(IpcPolicyError::CallerDenied);
    }
    if !validate_enum_args(&registered.rule.args, &req.args) {
        return Err(IpcPolicyError::InvalidArgs);
    }
    Ok(())
}

fn check_inbound_rate_limit(
    registered: &RegisteredAction,
    now_ms: u64,
    min_interval_ms: u64,
) -> Result<(), IpcPolicyError> {
    if let Some(last) = registered.last_accepted_ms
        && now_ms < last.saturating_add(min_interval_ms)
    {
        return Err(IpcPolicyError::RateLimited);
    }
    Ok(())
}

fn validate_enum_args(schemas: &[ArgSchema], args: &[String]) -> bool {
    if schemas.len() != args.len() {
        return false;
    }
    schemas.iter().zip(args.iter()).all(|(schema, value)| {
        let ArgSchema::Enum { values } = schema;
        values.iter().any(|allowed| allowed == value)
    })
}
