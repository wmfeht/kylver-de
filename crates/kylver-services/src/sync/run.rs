// SPDX-License-Identifier: MIT

use crate::ServiceError;
use kylver_luau::{ManifestSource, SyncPlan};
use kylver_protocol::ipc::{SyncRunReport, SyncTargetRunOutcome, SyncTargetState};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{SyncRuntimeInputs, SyncService, TargetLedgerEntry, sha256_hex};

use super::execute::Execution;
use super::plan::{Request, Target};

impl SyncService {
    /// Executes sync for all active targets (or a single explicit `target_filter`), writing changed
    /// files atomically, guarding against conflicts on manually edited `write` targets (unless
    /// `force` is `true`), updating the ledger and pre-first-touch backups, and firing reload
    /// hooks only for targets whose files or GSettings actually changed.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if an explicit `target_filter` does not match any
    /// discovered sync plugin, or [`ServiceError`] if persisting the state ledger fails.
    pub fn run(
        &self,
        target_filter: Option<&str>,
        force: bool,
        inputs: &SyncRuntimeInputs,
    ) -> Result<SyncRunReport, ServiceError> {
        let _exec_guard = self
            .inner
            .exec_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        self.reload_ledger_from_disk()?;
        let (config, mut ledger, selected_plugins) = self.select_plugins(target_filter)?;
        let context_hash = inputs.context_hash(config.tone);
        let now_unix = now_unix_secs();
        let mut outcomes = Vec::new();
        let mut ledger_dirty = false;

        let request = Request {
            inputs,
            explicit: target_filter.is_some(),
        };
        for plugin in selected_plugins {
            let Some(target) = self.prepare_target(&plugin, &config, &request) else {
                continue;
            };
            let entry = ledger.targets.entry(target.id.to_owned()).or_default();
            let (outcome, changed) = match plugin.reduce(&target.context) {
                Ok(plan) => {
                    let plan_hash = compute_plan_hash(&plan);
                    let trusted_exec = plugin.source() == ManifestSource::Bundled
                        || config.is_trusted_exec_target(target.id);
                    let previous = entry.clone();
                    let outcome = Execution {
                        service: self,
                        target_id: target.id,
                        force,
                        trusted_exec,
                        entry,
                    }
                    .execute(&plan);
                    let changed = update_ledger(entry, previous, &outcome, plan_hash);
                    (outcome, changed)
                }
                Err(err) => reduction_error(&target, entry, err.to_string()),
            };
            if changed {
                entry.last_run_unix = Some(now_unix);
                ledger_dirty = true;
            }
            outcomes.push(outcome);
        }

        if ledger.last_context_hash.as_deref() != Some(context_hash.as_str()) {
            ledger.last_context_hash = Some(context_hash);
            ledger_dirty = true;
        }
        ledger_dirty |= clear_pending(&mut ledger, target_filter, config.enabled, &outcomes);

        if ledger_dirty {
            self.save_ledger(ledger)?;
        }

        Ok(SyncRunReport { targets: outcomes })
    }
}

fn is_blocked_outcome(outcome: &SyncTargetRunOutcome) -> bool {
    matches!(
        outcome.status,
        SyncTargetState::Conflict | SyncTargetState::Error
    )
}

fn is_target_blocked(outcomes: &[SyncTargetRunOutcome], target_id: &str) -> bool {
    outcomes
        .iter()
        .any(|o| o.target_id == target_id && is_blocked_outcome(o))
}

fn clear_pending(
    ledger: &mut super::SyncLedger,
    target_filter: Option<&str>,
    enabled: bool,
    outcomes: &[SyncTargetRunOutcome],
) -> bool {
    if let Some(filter) = target_filter {
        return !is_target_blocked(outcomes, filter) && ledger.pending_targets.remove(filter);
    }
    if !enabled {
        return false;
    }
    let any_blocked = outcomes.iter().any(is_blocked_outcome);
    let cleared_global = !any_blocked && std::mem::take(&mut ledger.pending_global);
    let prev_len = ledger.pending_targets.len();
    ledger
        .pending_targets
        .retain(|id| is_target_blocked(outcomes, id));
    cleared_global || ledger.pending_targets.len() != prev_len
}

fn reduction_error(
    target: &Target<'_>,
    entry: &mut TargetLedgerEntry,
    msg: String,
) -> (SyncTargetRunOutcome, bool) {
    let same_error = entry.last_status == SyncTargetState::Error
        && entry.last_error.as_deref() == Some(msg.as_str());
    let changed = entry.last_run_unix.is_none() || !same_error;
    if changed {
        entry.last_status = SyncTargetState::Error;
        entry.last_error = Some(msg.clone());
    }
    let outcome = SyncTargetRunOutcome {
        target_id: target.id.to_owned(),
        status: SyncTargetState::Error,
        error: Some(msg),
        ..SyncTargetRunOutcome::default()
    };
    (outcome, changed)
}

fn update_ledger(
    entry: &mut TargetLedgerEntry,
    previous: TargetLedgerEntry,
    outcome: &SyncTargetRunOutcome,
    plan_hash: String,
) -> bool {
    // Preserve a successful owned target's status on a no-op. Compare before
    // stamping the run time so an identical skipped pass never writes the ledger.
    entry.last_status = match outcome.status {
        SyncTargetState::Skipped
            if entry.last_status == SyncTargetState::Ok && !entry.owned_files.is_empty() =>
        {
            SyncTargetState::Ok
        }
        other => other,
    };
    entry.last_plan_hash = Some(plan_hash);
    entry.last_error = outcome.error.clone();
    entry.conflict_paths = outcome.conflicts.clone();
    let new_state = previous.last_run_unix.is_none() || *entry != previous;
    new_state || did_work(outcome)
}

fn did_work(outcome: &SyncTargetRunOutcome) -> bool {
    let touched = outcome.files_written > 0 || outcome.gsettings_changed > 0;
    let ran = outcome.status != SyncTargetState::Skipped || outcome.reloads_fired > 0;
    touched || ran
}

fn compute_plan_hash(plan: &SyncPlan) -> String {
    let bytes = serde_json::to_vec(plan).unwrap_or_default();
    format!("sha256:{}", sha256_hex(&bytes))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
