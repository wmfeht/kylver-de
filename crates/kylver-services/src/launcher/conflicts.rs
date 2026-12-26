// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use kylver_luau::{NormalizedPredicate, PredicateKind};
use serde::{Deserialize, Serialize};

pub const LAUNCHER_CONFLICT_MANAGE_ACTION_KEY: &str = "manage-launcher-providers";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ConflictFallback {
    BuiltIn { provider_id: String },
    LiteralSearch,
    Disabled,
}

impl ConflictFallback {
    #[must_use]
    pub fn description(&self) -> String {
        match self {
            Self::BuiltIn { provider_id } => format!("built-in fallback ({provider_id})"),
            Self::LiteralSearch => "literal built-in search".to_owned(),
            Self::Disabled => "disabled (built-in feature is turned off)".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConflictDiagnostic {
    pub predicate: String,
    pub display_trigger: String,
    pub provider_ids: Vec<String>,
    pub fallback: ConflictFallback,
    pub summary: String,
}

impl ProviderConflictDiagnostic {
    #[must_use]
    pub fn new(
        predicate: &NormalizedPredicate,
        mut provider_ids: Vec<String>,
        fallback: ConflictFallback,
    ) -> Self {
        provider_ids.sort();
        provider_ids.dedup();
        let display_trigger = predicate.display_trigger().to_owned();
        let ids_text = provider_ids.join(", ");
        let summary = format!(
            "Conflict on `{display_trigger}` ({}): claimed by {ids_text}. Using {}.",
            predicate.canonical,
            fallback.description()
        );
        Self {
            predicate: predicate.canonical.clone(),
            display_trigger,
            provider_ids,
            fallback,
            summary,
        }
    }

    #[must_use]
    pub fn dedup_key(&self) -> String {
        let fallback_tag = match &self.fallback {
            ConflictFallback::BuiltIn { provider_id } => format!("builtin:{provider_id}"),
            ConflictFallback::LiteralSearch => "literal".to_owned(),
            ConflictFallback::Disabled => "disabled".to_owned(),
        };
        format!(
            "{}|{}|{}",
            self.predicate,
            self.provider_ids.join(","),
            fallback_tag
        )
    }

    #[must_use]
    pub fn notification_sync_tag(&self) -> String {
        format!("kylver.launcher.conflict.{}", self.predicate)
    }

    #[must_use]
    pub fn matches_query(&self, trimmed_query: &str) -> bool {
        if let Some(prefix) = self.predicate.strip_prefix("prefix:") {
            return trimmed_query.starts_with(prefix);
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRuntimeDiagnostic {
    pub provider_id: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherProviderDiagnostics {
    pub conflicts: Vec<ProviderConflictDiagnostic>,
    pub errors: Vec<ProviderRuntimeDiagnostic>,
}

impl LauncherProviderDiagnostics {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.conflicts.is_empty() && self.errors.is_empty()
    }

    #[must_use]
    pub fn conflict_for_query(&self, query: &str) -> Option<&ProviderConflictDiagnostic> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.conflicts
            .iter()
            .filter(|c| c.matches_query(trimmed))
            .max_by_key(|c| c.display_trigger.len())
    }

    #[must_use]
    pub fn conflict_dedup_keys(&self) -> BTreeSet<String> {
        self.conflicts
            .iter()
            .map(ProviderConflictDiagnostic::dedup_key)
            .collect()
    }

    pub fn record_error(&mut self, provider_id: &str, message: impl Into<String>) {
        let msg = message.into();
        if let Some(existing) = self
            .errors
            .iter_mut()
            .find(|e| e.provider_id == provider_id)
        {
            existing.message = msg;
        } else {
            self.errors.push(ProviderRuntimeDiagnostic {
                provider_id: provider_id.to_owned(),
                message: msg,
            });
            self.errors
                .sort_by(|a, b| a.provider_id.cmp(&b.provider_id));
        }
    }

    pub fn clear_error(&mut self, provider_id: &str) {
        self.errors.retain(|e| e.provider_id != provider_id);
    }

    pub fn record_sanitized_error(
        &mut self,
        provider_id: &str,
        message: &str,
        redact_terms: &[&str],
    ) {
        let leaks_query = redact_terms
            .iter()
            .any(|term| !term.is_empty() && message.contains(term));
        let sanitized = if leaks_query {
            "provider execution failed"
        } else {
            message
        };
        self.record_error(provider_id, sanitized);
    }

    pub fn upsert_conflict(&mut self, conflict: ProviderConflictDiagnostic) {
        if let Some(existing) = self
            .conflicts
            .iter_mut()
            .find(|c| c.predicate == conflict.predicate)
        {
            *existing = conflict;
        } else {
            self.conflicts.push(conflict);
            self.conflicts.sort_by(|a, b| a.predicate.cmp(&b.predicate));
        }
    }
}

pub(crate) fn collect_predicate_claims(
    providers: &[(String, Vec<NormalizedPredicate>)],
) -> BTreeMap<NormalizedPredicate, BTreeSet<String>> {
    let mut claims: BTreeMap<NormalizedPredicate, BTreeSet<String>> = BTreeMap::new();
    for (id, preds) in providers {
        for pred in preds {
            claims.entry(pred.clone()).or_default().insert(id.clone());
        }
    }
    claims
}

pub(crate) fn longest_matching_prefix<'a, V>(
    map: &'a BTreeMap<NormalizedPredicate, V>,
    trimmed_query: &str,
) -> Option<(&'a NormalizedPredicate, &'a V)> {
    map.iter()
        .filter(|(pred, _)| {
            pred.kind == PredicateKind::Prefix && trimmed_query.starts_with(pred.value.as_str())
        })
        .max_by_key(|(pred, _)| pred.value.len())
}
