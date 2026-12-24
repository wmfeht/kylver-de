// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_protocol::automation::{
    Capability, ErrorCode, ObservationPhase, Operation, Reply, Status,
    command::{After, Command, TypedRequest},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::grants::{Access, Target};

#[cfg(test)]
mod tests;

pub const HISTORY_LIMIT: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MutationKey<'a> {
    pub request_id: &'a str,
    pub op: Operation,
    pub digest: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservationRequest {
    pub after: After,
    pub mutation_capability: Capability,
    pub target: Target,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    New,
    Replay(Reply),
    InFlight,
    Unknown(ErrorCode),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EntryState {
    InFlight,
    Completed(Reply),
    Unknown { reason: ErrorCode },
}

#[derive(Clone, Debug)]
struct Entry {
    op: Operation,
    digest: [u8; 32],
    state: EntryState,
    auth_tag: Option<u64>,
}

#[derive(Default)]
pub struct History {
    entries: HashMap<String, Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservationPlan {
    pub after: After,
    pub access: Access,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub op: Operation,
    pub request_id: String,
    pub dry_run: bool,
    pub target_ref: Option<String>,
    pub pending_dependent_checks: Vec<usize>,
    pub observation: Option<ObservationPlan>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryError {
    Rejected(ErrorCode),
    Unknown(ErrorCode),
}

pub const fn effective_dry_run(session_dry_run: bool, request_dry_run: bool) -> bool {
    session_dry_run || request_dry_run
}

pub fn with_id(mut reply: Reply, id: Value) -> Reply {
    reply.id = id;
    reply
}

pub fn canonical_digest(request: &TypedRequest) -> Result<[u8; 32], ErrorCode> {
    let bytes = serde_json::to_vec(&(&request.command, request.require_strength))
        .map_err(|_| ErrorCode::Internal)?;
    Ok(Sha256::digest(bytes).into())
}

pub fn mutation_info(command: &Command) -> Option<(Operation, &str, bool)> {
    match command {
        Command::UiAct(cmd) => Some((Operation::UiAct, &cmd.request_id, cmd.dry_run)),
        Command::InputPerform(cmd) => Some((Operation::InputPerform, &cmd.request_id, cmd.dry_run)),
        Command::WindowManage(cmd) => Some((Operation::WindowManage, &cmd.request_id, cmd.dry_run)),
        Command::DesktopManage(cmd) => {
            Some((Operation::DesktopManage, &cmd.request_id, cmd.dry_run))
        }
        Command::Sequence(cmd) => Some((Operation::Sequence, &cmd.request_id, cmd.dry_run)),
        _ => None,
    }
}

pub fn mutation_key(request: &TypedRequest) -> Result<Option<(MutationKey<'_>, bool)>, ErrorCode> {
    let Some((op, request_id, dry_run)) = mutation_info(&request.command) else {
        return Ok(None);
    };
    let digest = canonical_digest(request)?;
    Ok(Some((
        MutationKey {
            request_id,
            op,
            digest,
        },
        dry_run,
    )))
}

pub fn pending_dependent_checks(command: &Command) -> Vec<usize> {
    match command {
        Command::Sequence(seq) if seq.operation.steps.len() > 1 => {
            (1..seq.operation.steps.len()).collect()
        }
        _ => Vec::new(),
    }
}

pub fn observe_capability(after: After, mutation_capability: Capability) -> Option<Capability> {
    match after {
        After::None => None,
        After::Screenshot => Some(Capability::Capture),
        After::Ui if mutation_capability == Capability::AudioSetMuted => {
            Some(Capability::AudioInspect)
        }
        After::Ui | After::Desktop => Some(Capability::Inspect),
    }
}

pub fn preflight_observation(
    request: ObservationRequest,
    authorize: impl FnOnce(&Access) -> Result<(), ErrorCode>,
) -> Result<Option<ObservationPlan>, ErrorCode> {
    let Some(capability) = observe_capability(request.after, request.mutation_capability) else {
        return Ok(None);
    };
    let access = Access {
        capability,
        target: request.target,
        generation: request.generation,
    };
    authorize(&access)?;
    Ok(Some(ObservationPlan {
        after: request.after,
        access,
    }))
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn op(&self, request_id: &str) -> Option<Operation> {
        self.entries.get(request_id).map(|entry| entry.op)
    }

    pub fn auth_tag(&self, request_id: &str) -> Option<u64> {
        self.entries
            .get(request_id)
            .and_then(|entry| entry.auth_tag)
    }

    pub fn set_auth_tag(&mut self, request_id: &str, tag: u64) {
        if let Some(entry) = self.entries.get_mut(request_id) {
            entry.auth_tag = Some(tag);
        }
    }

    pub fn check(
        &self,
        key: &MutationKey<'_>,
        alive: bool,
        authorize: impl FnOnce() -> Result<(), ErrorCode>,
    ) -> Result<Lookup, ErrorCode> {
        if !alive {
            return Err(ErrorCode::Revoked);
        }
        let Some(entry) = self.entries.get(key.request_id) else {
            return if self.entries.len() >= HISTORY_LIMIT {
                Err(ErrorCode::Unavailable)
            } else {
                Ok(Lookup::New)
            };
        };
        if entry.digest != key.digest {
            return Err(ErrorCode::RequestConflict);
        }
        authorize()?;
        Ok(match &entry.state {
            EntryState::InFlight => Lookup::InFlight,
            EntryState::Completed(reply) => Lookup::Replay(reply.clone()),
            EntryState::Unknown { reason } => Lookup::Unknown(*reason),
        })
    }

    pub fn reserve(&mut self, key: &MutationKey<'_>) -> Result<(), ErrorCode> {
        if self.entries.contains_key(key.request_id) {
            return Err(ErrorCode::RequestConflict);
        }
        if self.entries.len() >= HISTORY_LIMIT {
            return Err(ErrorCode::Unavailable);
        }
        self.entries.insert(
            key.request_id.to_owned(),
            Entry {
                op: key.op,
                digest: key.digest,
                state: EntryState::InFlight,
                auth_tag: None,
            },
        );
        Ok(())
    }

    pub fn finish(&mut self, request_id: &str, reply: Reply) -> Result<(), ErrorCode> {
        let entry = self
            .entries
            .get_mut(request_id)
            .ok_or(ErrorCode::NotFound)?;
        if !matches!(entry.state, EntryState::InFlight) {
            return Err(ErrorCode::RequestConflict);
        }
        entry.state = EntryState::Completed(reply);
        Ok(())
    }

    pub fn record_refusal(&mut self, key: &MutationKey<'_>, reply: Reply) -> Result<(), ErrorCode> {
        self.reserve(key)?;
        self.finish(key.request_id, reply)
    }

    pub fn mark_unknown(&mut self, request_id: &str, reason: ErrorCode) -> Result<(), ErrorCode> {
        let entry = self
            .entries
            .get_mut(request_id)
            .ok_or(ErrorCode::NotFound)?;
        match entry.state {
            EntryState::InFlight => {
                entry.state = EntryState::Unknown { reason };
                Ok(())
            }
            EntryState::Unknown { .. } => Ok(()),
            EntryState::Completed(_) => Err(ErrorCode::RequestConflict),
        }
    }

    pub fn mark_all_in_flight_unknown(&mut self, reason: ErrorCode) {
        for entry in self.entries.values_mut() {
            if matches!(entry.state, EntryState::InFlight) {
                entry.state = EntryState::Unknown { reason };
            }
        }
    }

    pub fn query(
        &self,
        request_id: &str,
        alive: bool,
        authorize: impl FnOnce() -> Result<(), ErrorCode>,
    ) -> Result<Reply, ErrorCode> {
        if !alive {
            return Err(ErrorCode::Revoked);
        }
        authorize()?;
        let entry = self.entries.get(request_id).ok_or(ErrorCode::NotFound)?;
        Ok(match &entry.state {
            EntryState::Completed(reply) => reply.clone(),
            EntryState::InFlight => in_flight_reply(Value::Null, request_id),
            EntryState::Unknown { reason } => unknown_reply(Value::Null, request_id, *reason),
        })
    }
}

pub fn in_flight_reply(envelope_id: Value, request_id: &str) -> Reply {
    let mut fields = Map::new();
    fields.insert("request_id".into(), json!(request_id));
    fields.insert("status".into(), json!(Status::Unknown));
    fields.insert("in_flight".into(), json!(true));
    Reply::success(envelope_id, fields)
}

pub fn unknown_reply(envelope_id: Value, request_id: &str, reason: ErrorCode) -> Reply {
    let mut fields = Map::new();
    fields.insert("request_id".into(), json!(request_id));
    fields.insert("status".into(), json!(Status::Unknown));
    fields.insert("reason".into(), json!(reason));
    Reply::success(envelope_id, fields)
}

fn base_fields(plan: &Plan, status: Status, delivered: bool) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("request_id".into(), json!(plan.request_id));
    fields.insert("status".into(), json!(status));
    fields.insert("delivered".into(), json!(delivered));
    if let Some(target) = &plan.target_ref {
        fields.insert("ref".into(), json!(target));
    }
    fields
}

pub fn rehearsed_reply(envelope_id: Value, plan: &Plan) -> Reply {
    let mut fields = base_fields(plan, Status::Rehearsed, false);
    fields.insert("would_act".into(), json!(plan.op));
    if plan.op == Operation::Sequence {
        fields.insert(
            "pending_dependent_checks".into(),
            json!(plan.pending_dependent_checks),
        );
    }
    Reply::success(envelope_id, fields)
}

pub fn attach_observation(
    reply: &mut Reply,
    phase: ObservationPhase,
    result: Result<Value, ErrorCode>,
) {
    match result {
        Ok(mut value) => {
            if let Some(object) = value.as_object_mut() {
                object.insert("phase".into(), json!(phase));
            }
            reply.fields.insert("observation".into(), value);
        }
        Err(code) => {
            reply
                .fields
                .insert("observation_error".into(), json!({ "code": code }));
        }
    }
}

fn attach_optional_observation(
    reply: &mut Reply,
    plan: &Plan,
    phase: ObservationPhase,
    observe: impl FnOnce(&ObservationPlan) -> Result<Value, ErrorCode>,
) {
    if let Some(obs_plan) = &plan.observation {
        attach_observation(reply, phase, observe(obs_plan));
    }
}

pub fn settle(
    history: &mut History,
    plan: &Plan,
    deliver: impl FnOnce(&Plan) -> Result<(Status, bool), DeliveryError>,
    observe: impl FnOnce(&ObservationPlan) -> Result<Value, ErrorCode>,
) -> Result<Reply, ErrorCode> {
    match history.entries.get(&plan.request_id).map(|e| &e.state) {
        None => return Err(ErrorCode::NotFound),
        Some(EntryState::InFlight) => {}
        Some(EntryState::Completed(_) | EntryState::Unknown { .. }) => {
            return Err(ErrorCode::RequestConflict);
        }
    }
    let reply = if plan.dry_run {
        let mut reply = rehearsed_reply(Value::Null, plan);
        attach_optional_observation(&mut reply, plan, ObservationPhase::Current, observe);
        reply
    } else {
        match deliver(plan) {
            Ok((status, delivered)) => {
                let mut reply = Reply::success(Value::Null, base_fields(plan, status, delivered));
                attach_optional_observation(&mut reply, plan, ObservationPhase::After, observe);
                reply
            }
            Err(DeliveryError::Rejected(code)) => {
                let mut reply = Reply::failure(Value::Null, code, "mutation refused");
                reply.fields = base_fields(plan, Status::Rejected, false);
                reply
            }
            Err(DeliveryError::Unknown(code)) => {
                history.mark_unknown(&plan.request_id, code)?;
                return Ok(unknown_reply(Value::Null, &plan.request_id, code));
            }
        }
    };
    history.finish(&plan.request_id, reply.clone())?;
    Ok(reply)
}
