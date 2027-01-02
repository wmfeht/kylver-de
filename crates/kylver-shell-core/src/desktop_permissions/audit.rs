// SPDX-License-Identifier: MIT

use std::collections::VecDeque;

pub const DEFAULT_AUDIT_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditOutcome {
    Allowed,
    Succeeded,
    Denied,
    InvalidProvenance,
    Busy,
    Cooldown,
    QuotaExceeded,
    Cancelled,
    TimedOut,
    Overflow,
    Failed,
    LateResultDropped,
    AliasRejected,
    RateLimited,
    StateBlocked,
    InvalidArgs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub timestamp_ms: u64,
    pub placement_id: String,
    pub rule_id: String,
    pub outcome: AuditOutcome,
    pub timing_ms: u64,
    pub byte_count: usize,
}

#[derive(Debug, Clone)]
pub struct AuditLog {
    capacity: usize,
    entries: VecDeque<AuditEntry>,
}

impl Default for AuditLog {
    fn default() -> Self {
        Self::new(DEFAULT_AUDIT_CAPACITY)
    }
}

impl AuditLog {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            entries: VecDeque::with_capacity(cap),
        }
    }

    pub fn record(&mut self, entry: AuditEntry) {
        if self.entries.len() == self.capacity {
            let _ = self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    #[must_use]
    pub fn entries(&self) -> &VecDeque<AuditEntry> {
        &self.entries
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
