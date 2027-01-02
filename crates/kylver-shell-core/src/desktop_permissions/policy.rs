// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use thiserror::Error;
use tokio::sync::watch;

use super::audit::{AuditEntry, AuditLog, AuditOutcome, DEFAULT_AUDIT_CAPACITY};
use super::grants::GrantDecision;

pub const DEFAULT_MAX_IN_FLIGHT_PER_INSTANCE: usize = 4;
pub const DEFAULT_MAX_IN_FLIGHT_PER_PACKAGE: usize = 8;

#[derive(Debug)]
pub struct ActivationToken {
    nonce: u64,
    placement_id: String,
    generation: u64,
    node_key: String,
}

#[derive(Debug)]
pub struct TimerDeliveryToken {
    nonce: u64,
    placement_id: String,
    generation: u64,
    timer_key: String,
    revision: u64,
}

#[derive(Debug)]
pub enum DispatchProvenance {
    Activation(ActivationToken),
    Timer(TimerDeliveryToken),
    FrameTick,
    IpcSender,
    Completion,
    Preview,
    ForgedTag,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchTrigger {
    Activate,
    Timer { timer_key: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRequest {
    pub placement_id: String,
    pub package_id: String,
    pub generation: u64,
    pub rule_id: String,
    pub effect_key: String,
    pub node_key: Option<String>,
    pub timer_revision: Option<u64>,
    pub trigger: DispatchTrigger,
    pub min_interval_ms: u64,
    pub grant_decision: GrantDecision,
    pub grant_revision: u64,
}

#[derive(Debug, Clone)]
pub struct DispatchTicket {
    pub ticket_id: u64,
    pub placement_id: String,
    pub package_id: String,
    pub generation: u64,
    pub rule_id: String,
    pub effect_key: String,
    pub grant_revision: u64,
    cancel_rx: watch::Receiver<bool>,
}

impl DispatchTicket {
    #[must_use]
    pub fn cancel_receiver(&self) -> watch::Receiver<bool> {
        self.cancel_rx.clone()
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerTokenParams<'a> {
    pub placement_id: &'a str,
    pub generation: u64,
    pub timer_key: &'a str,
    pub revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchResultMeta {
    pub current_grant_revision: u64,
    pub outcome: AuditOutcome,
    pub now_ms: u64,
    pub timing_ms: u64,
    pub byte_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyConfig {
    pub max_in_flight_per_instance: usize,
    pub max_in_flight_per_package: usize,
    pub audit_capacity: usize,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            max_in_flight_per_instance: DEFAULT_MAX_IN_FLIGHT_PER_INSTANCE,
            max_in_flight_per_package: DEFAULT_MAX_IN_FLIGHT_PER_PACKAGE,
            audit_capacity: DEFAULT_AUDIT_CAPACITY,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PolicyError {
    #[error("session is locked")]
    Locked,
    #[error("placement is inactive or generation is stale")]
    StaleGeneration,
    #[error("permission denied or pending")]
    Denied,
    #[error("invalid or replayed dispatch provenance")]
    InvalidProvenance,
    #[error("operation already in flight for effect key")]
    Busy,
    #[error("rule is cooling down")]
    Cooldown,
    #[error("quota exceeded")]
    QuotaExceeded,
}

struct InFlightEntry {
    ticket_id: u64,
    placement_id: String,
    package_id: String,
    generation: u64,
    rule_id: String,
    grant_revision: u64,
    cancel_tx: watch::Sender<bool>,
}

#[derive(Debug, Default)]
struct ActivePlacement {
    generation: u64,
}

pub struct PolicyEnforcer {
    config: PolicyConfig,
    locked: bool,
    next_id: u64,
    active_placements: BTreeMap<String, ActivePlacement>,
    activation_nonces: BTreeMap<u64, (String, u64)>,
    timer_nonces: BTreeMap<u64, (String, u64)>,
    cooldowns: BTreeMap<(String, String), u64>,
    in_flight: BTreeMap<(String, String), InFlightEntry>,
    audit: AuditLog,
}

impl Default for PolicyEnforcer {
    fn default() -> Self {
        Self::new(PolicyConfig::default())
    }
}

impl PolicyEnforcer {
    #[must_use]
    pub fn new(config: PolicyConfig) -> Self {
        Self {
            audit: AuditLog::new(config.audit_capacity),
            config,
            locked: false,
            next_id: 1,
            active_placements: BTreeMap::new(),
            activation_nonces: BTreeMap::new(),
            timer_nonces: BTreeMap::new(),
            cooldowns: BTreeMap::new(),
            in_flight: BTreeMap::new(),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id.max(1);
        self.next_id = id.saturating_add(1);
        id
    }

    pub fn activate_placement(&mut self, placement_id: &str, generation: u64) {
        self.cancel_placement(placement_id);
        self.active_placements
            .insert(placement_id.to_owned(), ActivePlacement { generation });
    }

    pub fn replace_placement(&mut self, placement_id: &str, new_generation: u64) {
        self.activate_placement(placement_id, new_generation);
    }

    pub fn disable_placement(&mut self, placement_id: &str) {
        self.active_placements.remove(placement_id);
        self.cancel_placement(placement_id);
    }

    pub fn remove_placement(&mut self, placement_id: &str) {
        self.disable_placement(placement_id);
        self.cooldowns.retain(|(pid, _), _| pid != placement_id);
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
        if locked {
            self.activation_nonces.clear();
            self.timer_nonces.clear();
            for entry in self.in_flight.values() {
                let _ = entry.cancel_tx.send(true);
            }
            self.in_flight.clear();
        }
    }

    pub fn revoke_rule(&mut self, placement_id: &str, rule_id: &str) {
        self.in_flight.retain(|(pid, _), entry| {
            let cancel = pid == placement_id && entry.rule_id == rule_id;
            if cancel {
                let _ = entry.cancel_tx.send(true);
            }
            !cancel
        });
    }

    fn cancel_placement(&mut self, placement_id: &str) {
        self.activation_nonces
            .retain(|_, (pid, _)| pid != placement_id);
        self.timer_nonces.retain(|_, (pid, _)| pid != placement_id);
        self.in_flight.retain(|(pid, _), entry| {
            let cancel = pid == placement_id;
            if cancel {
                let _ = entry.cancel_tx.send(true);
            }
            !cancel
        });
    }

    pub fn issue_activation_token(
        &mut self,
        placement_id: &str,
        generation: u64,
        node_key: &str,
    ) -> Option<ActivationToken> {
        if self.locked || node_key.trim().is_empty() {
            return None;
        }
        let active = self.active_placements.get(placement_id)?;
        if active.generation != generation {
            return None;
        }
        let nonce = self.alloc_id();
        self.activation_nonces
            .insert(nonce, (placement_id.to_owned(), generation));
        Some(ActivationToken {
            nonce,
            placement_id: placement_id.to_owned(),
            generation,
            node_key: node_key.to_owned(),
        })
    }

    pub fn issue_timer_token(
        &mut self,
        params: TimerTokenParams<'_>,
    ) -> Option<TimerDeliveryToken> {
        if self.locked || params.timer_key.trim().is_empty() {
            return None;
        }
        let active = self.active_placements.get(params.placement_id)?;
        if active.generation != params.generation {
            return None;
        }
        let nonce = self.alloc_id();
        self.timer_nonces
            .insert(nonce, (params.placement_id.to_owned(), params.generation));
        Some(TimerDeliveryToken {
            nonce,
            placement_id: params.placement_id.to_owned(),
            generation: params.generation,
            timer_key: params.timer_key.to_owned(),
            revision: params.revision,
        })
    }

    pub fn authorize_dispatch(
        &mut self,
        req: &DispatchRequest,
        provenance: DispatchProvenance,
        now_ms: u64,
    ) -> Result<DispatchTicket, PolicyError> {
        if self.locked {
            self.log_event(req, now_ms, AuditOutcome::StateBlocked);
            return Err(PolicyError::Locked);
        }
        if !self.is_active(req.placement_id.as_str(), req.generation) {
            self.log_event(req, now_ms, AuditOutcome::Cancelled);
            return Err(PolicyError::StaleGeneration);
        }
        if req.grant_decision != GrantDecision::Granted {
            self.log_event(req, now_ms, AuditOutcome::Denied);
            return Err(PolicyError::Denied);
        }
        if !self.consume_provenance(req, provenance) {
            self.log_event(req, now_ms, AuditOutcome::InvalidProvenance);
            return Err(PolicyError::InvalidProvenance);
        }
        if let Err(err) = self.check_limits(req, now_ms) {
            let outcome = match err {
                PolicyError::Busy => AuditOutcome::Busy,
                PolicyError::Cooldown => AuditOutcome::Cooldown,
                PolicyError::QuotaExceeded => AuditOutcome::QuotaExceeded,
                _ => AuditOutcome::Failed,
            };
            self.log_event(req, now_ms, outcome);
            return Err(err);
        }
        Ok(self.register_ticket(req, now_ms))
    }

    fn is_active(&self, placement_id: &str, generation: u64) -> bool {
        self.active_placements
            .get(placement_id)
            .is_some_and(|p| p.generation == generation)
    }

    fn consume_activation(&mut self, req: &DispatchRequest, tok: ActivationToken) -> bool {
        let Some((pid, generation)) = self.activation_nonces.remove(&tok.nonce) else {
            return false;
        };
        pid == tok.placement_id
            && generation == tok.generation
            && tok.placement_id == req.placement_id
            && tok.generation == req.generation
            && req.node_key.as_deref() == Some(tok.node_key.as_str())
    }

    fn consume_timer(
        &mut self,
        req: &DispatchRequest,
        timer_key: &str,
        tok: TimerDeliveryToken,
    ) -> bool {
        let Some((pid, generation)) = self.timer_nonces.remove(&tok.nonce) else {
            return false;
        };
        let rev_ok = req.timer_revision == Some(tok.revision);
        pid == tok.placement_id
            && generation == tok.generation
            && tok.placement_id == req.placement_id
            && tok.generation == req.generation
            && tok.timer_key == timer_key
            && rev_ok
    }

    fn consume_provenance(
        &mut self,
        req: &DispatchRequest,
        provenance: DispatchProvenance,
    ) -> bool {
        match (&req.trigger, provenance) {
            (DispatchTrigger::Activate, DispatchProvenance::Activation(tok)) => {
                self.consume_activation(req, tok)
            }
            (DispatchTrigger::Timer { timer_key }, DispatchProvenance::Timer(tok)) => {
                self.consume_timer(req, timer_key, tok)
            }
            (_, DispatchProvenance::Activation(tok)) => {
                self.activation_nonces.remove(&tok.nonce);
                false
            }
            (_, DispatchProvenance::Timer(tok)) => {
                self.timer_nonces.remove(&tok.nonce);
                false
            }
            _ => false,
        }
    }

    fn check_limits(&self, req: &DispatchRequest, now_ms: u64) -> Result<(), PolicyError> {
        let effect_slot = (req.placement_id.clone(), req.effect_key.clone());
        if self.in_flight.contains_key(&effect_slot) {
            return Err(PolicyError::Busy);
        }
        let rule_key = (req.placement_id.clone(), req.rule_id.clone());
        if let Some(&last_ms) = self.cooldowns.get(&rule_key)
            && now_ms < last_ms.saturating_add(req.min_interval_ms)
        {
            return Err(PolicyError::Cooldown);
        }
        let inst_count = self
            .in_flight
            .values()
            .filter(|e| e.placement_id == req.placement_id)
            .count();
        if inst_count >= self.config.max_in_flight_per_instance {
            return Err(PolicyError::QuotaExceeded);
        }
        let pkg_count = self
            .in_flight
            .values()
            .filter(|e| e.package_id == req.package_id)
            .count();
        if pkg_count >= self.config.max_in_flight_per_package {
            return Err(PolicyError::QuotaExceeded);
        }
        Ok(())
    }

    fn register_ticket(&mut self, req: &DispatchRequest, now_ms: u64) -> DispatchTicket {
        let ticket_id = self.alloc_id();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.cooldowns
            .insert((req.placement_id.clone(), req.rule_id.clone()), now_ms);
        self.in_flight.insert(
            (req.placement_id.clone(), req.effect_key.clone()),
            InFlightEntry {
                ticket_id,
                placement_id: req.placement_id.clone(),
                package_id: req.package_id.clone(),
                generation: req.generation,
                rule_id: req.rule_id.clone(),
                grant_revision: req.grant_revision,
                cancel_tx,
            },
        );
        self.log_event(req, now_ms, AuditOutcome::Allowed);
        DispatchTicket {
            ticket_id,
            placement_id: req.placement_id.clone(),
            package_id: req.package_id.clone(),
            generation: req.generation,
            rule_id: req.rule_id.clone(),
            effect_key: req.effect_key.clone(),
            grant_revision: req.grant_revision,
            cancel_rx,
        }
    }

    fn is_ticket_live(&self, ticket: &DispatchTicket, current_grant_revision: u64) -> bool {
        if self.locked || ticket.is_cancelled() {
            return false;
        }
        if ticket.grant_revision != current_grant_revision {
            return false;
        }
        if !self.is_active(&ticket.placement_id, ticket.generation) {
            return false;
        }
        let key = (ticket.placement_id.clone(), ticket.effect_key.clone());
        self.in_flight.get(&key).is_some_and(|e| {
            e.ticket_id == ticket.ticket_id
                && e.generation == ticket.generation
                && e.grant_revision == current_grant_revision
        })
    }

    pub fn accept_result(&mut self, ticket: &DispatchTicket, meta: DispatchResultMeta) -> bool {
        let valid = self.is_ticket_live(ticket, meta.current_grant_revision);
        let key = (ticket.placement_id.clone(), ticket.effect_key.clone());
        if self
            .in_flight
            .get(&key)
            .is_some_and(|e| e.ticket_id == ticket.ticket_id)
        {
            self.in_flight.remove(&key);
        }

        self.audit.record(AuditEntry {
            timestamp_ms: meta.now_ms,
            placement_id: ticket.placement_id.clone(),
            rule_id: ticket.rule_id.clone(),
            outcome: if valid {
                meta.outcome
            } else {
                AuditOutcome::LateResultDropped
            },
            timing_ms: meta.timing_ms,
            byte_count: meta.byte_count,
        });
        valid
    }

    fn log_event(&mut self, req: &DispatchRequest, timestamp_ms: u64, outcome: AuditOutcome) {
        self.audit.record(AuditEntry {
            timestamp_ms,
            placement_id: req.placement_id.clone(),
            rule_id: req.rule_id.clone(),
            outcome,
            timing_ms: 0,
            byte_count: 0,
        });
    }

    #[must_use]
    pub fn audit_log(&self) -> &AuditLog {
        &self.audit
    }

    #[cfg(test)]
    pub(super) fn pending_token_counts(&self) -> (usize, usize) {
        (self.activation_nonces.len(), self.timer_nonces.len())
    }
}
