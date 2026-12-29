// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use kylver_core::OutputId;
use kylver_protocol::ipc::{MonitorLayoutEntry, OutputSummary};
use tracing::warn;

use crate::output_management::restoration_order_rank;

use super::KylverState;
use super::monitor_config::{
    MonitorModeUpdate, MonitorPolicyUpdate, PendingDisplayConfirmation, pending_change_from_summary,
};

struct PlannedLayoutItem {
    target_id: OutputId,
    prev: OutputSummary,
    next: OutputSummary,
    policy: MonitorPolicyUpdate,
    confirm: bool,
    suppress_confirm_popover: bool,
}

fn normalized_mirror(summary: &OutputSummary) -> Option<&str> {
    summary
        .mirror_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_independent(summary: &OutputSummary) -> bool {
    summary.enabled && normalized_mirror(summary).is_none()
}

fn format_rollback_error(err: String, failed: &[(String, String)]) -> String {
    if failed.is_empty() {
        return err;
    }
    let details: Vec<String> = failed
        .iter()
        .map(|(name, rb_err)| format!("{name}: {rb_err}"))
        .collect();
    format!("{err}; rollback failed for {}", details.join(", "))
}

fn validate_mirror_target_chain(
    start_name: &str,
    by_name: &BTreeMap<String, &OutputSummary>,
) -> Result<(), String> {
    let mut visited = BTreeSet::new();
    visited.insert(start_name.to_ascii_lowercase());
    let mut current = start_name;
    while let Some(summary) = by_name.get(&current.to_ascii_lowercase()) {
        let Some(target) = normalized_mirror(summary) else {
            return Ok(());
        };
        let target_key = target.to_ascii_lowercase();
        if !visited.insert(target_key.clone()) {
            return Err(format!(
                "mirror cycle detected involving `{current}` and `{target}`"
            ));
        }
        let Some(target_summary) = by_name.get(&target_key) else {
            return Err(format!(
                "monitor `{current}` cannot mirror unknown monitor `{target}`"
            ));
        };
        if !target_summary.enabled {
            return Err(format!(
                "monitor `{current}` cannot mirror disabled monitor `{target}`"
            ));
        }
        current = &target_summary.name;
    }
    Ok(())
}

fn validate_projected_topology(projected: &[OutputSummary]) -> Result<(), String> {
    if !projected.iter().any(is_independent) {
        return Err("configuration leaves zero independent enabled outputs".to_owned());
    }
    let by_name: BTreeMap<String, &OutputSummary> = projected
        .iter()
        .map(|out| (out.name.to_ascii_lowercase(), out))
        .collect();
    for out in projected {
        if out.enabled && normalized_mirror(out).is_some() {
            validate_mirror_target_chain(&out.name, &by_name)?;
        }
    }
    Ok(())
}

fn visit_layout_target(
    idx: usize,
    targets: &[Option<usize>],
    state: &mut [u8],
    ordered: &mut Vec<usize>,
) {
    if state[idx] != 0 {
        return;
    }
    state[idx] = 1;
    if let Some(target_idx) = targets[idx] {
        visit_layout_target(target_idx, targets, state, ordered);
    }
    state[idx] = 2;
    ordered.push(idx);
}

fn mirror_target_indices<T>(
    items: &[T],
    summary: &impl Fn(&T) -> &OutputSummary,
) -> Vec<Option<usize>> {
    let name_to_idx: BTreeMap<String, usize> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| (summary(item).name.to_ascii_lowercase(), idx))
        .collect();
    items
        .iter()
        .map(|item| {
            let out = summary(item);
            if !out.enabled {
                return None;
            }
            let target = normalized_mirror(out)?;
            name_to_idx.get(&target.to_ascii_lowercase()).copied()
        })
        .collect()
}

fn topological_layout_order<T>(items: &[T], summary: impl Fn(&T) -> &OutputSummary) -> Vec<usize> {
    let mut ranked: Vec<usize> = (0..items.len()).collect();
    ranked.sort_by_key(|&idx| restoration_order_rank(summary(&items[idx])));
    let targets = mirror_target_indices(items, &summary);
    let mut state = vec![0u8; items.len()];
    let mut ordered = Vec::with_capacity(items.len());
    for idx in ranked {
        visit_layout_target(idx, &targets, &mut state, &mut ordered);
    }
    ordered
}

fn sort_planned_by_target(planned: Vec<PlannedLayoutItem>) -> Vec<PlannedLayoutItem> {
    let order = topological_layout_order(&planned, |item| &item.next);
    let mut slots: Vec<Option<PlannedLayoutItem>> = planned.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|idx| slots[idx].take())
        .collect()
}

fn rollback_applied_items(
    applied: &[PlannedLayoutItem],
    apply: &mut impl FnMut(OutputId, OutputSummary) -> Result<OutputSummary, String>,
) -> Vec<(String, String)> {
    let order = topological_layout_order(applied, |item| &item.prev);
    let mut failed = Vec::new();
    for idx in order {
        let prev_item = &applied[idx];
        if let Err(rb_err) = apply(prev_item.target_id, prev_item.prev.clone()) {
            warn!(
                output = %prev_item.prev.name,
                error = %rb_err,
                "failed to roll back output during MonitorCommand::ApplyLayout"
            );
            failed.push((prev_item.prev.name.clone(), rb_err));
        }
    }
    failed
}

fn apply_batch_with_rollback(
    items: &[PlannedLayoutItem],
    mut apply: impl FnMut(OutputId, OutputSummary) -> Result<OutputSummary, String>,
) -> Result<Vec<(usize, OutputSummary)>, String> {
    let mut committed = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        match apply(item.target_id, item.next.clone()) {
            Ok(updated) => committed.push((index, updated)),
            Err(err) => {
                let failed = rollback_applied_items(&items[..index], &mut apply);
                return Err(format_rollback_error(err, &failed));
            }
        }
    }
    Ok(committed)
}

impl KylverState {
    fn plan_layout_item(&self, entry: &MonitorLayoutEntry) -> Result<PlannedLayoutItem, String> {
        let target_id = self.resolve_monitor_set_target(&entry.name)?;
        let prev = self
            .outputs
            .get(target_id)
            .map(|out| out.info.clone())
            .ok_or_else(|| format!("unknown monitor `{}`", entry.name.trim()))?;
        let mut next = prev.clone();
        let mode_update = MonitorModeUpdate {
            width: entry.width,
            height: entry.height,
            refresh_mhz: entry.refresh_mhz,
            scale_120: entry.scale_120,
            transform: entry.transform,
            x: entry.x,
            y: entry.y,
        };
        Self::apply_monitor_mode_fields(&mut next, &mode_update)?;
        let policy = MonitorPolicyUpdate {
            mirror_of: entry.mirror_of.clone(),
            enabled: entry.enabled,
            vrr: entry.vrr,
            tearing: entry.tearing,
            hdr: entry.hdr,
        };
        self.apply_monitor_policy_fields(&mut next, &policy)?;
        Ok(PlannedLayoutItem {
            target_id,
            prev,
            next,
            policy,
            confirm: entry.confirm,
            suppress_confirm_popover: entry.suppress_confirm_popover,
        })
    }

    fn prepare_layout_plan(
        &self,
        entries: &[MonitorLayoutEntry],
    ) -> Result<Vec<PlannedLayoutItem>, String> {
        if entries.is_empty() {
            return Err("display layout must contain at least one monitor".to_owned());
        }
        let mut seen = BTreeSet::new();
        let mut planned = Vec::with_capacity(entries.len());
        for entry in entries {
            let item = self.plan_layout_item(entry)?;
            if !seen.insert(item.target_id) {
                return Err(format!(
                    "duplicate monitor `{}` in layout batch",
                    item.next.name
                ));
            }
            planned.push(item);
        }
        let projected: Vec<OutputSummary> = self
            .outputs
            .iter()
            .map(|out| {
                planned
                    .iter()
                    .find(|item| item.target_id == out.id)
                    .map_or_else(|| out.info.clone(), |item| item.next.clone())
            })
            .collect();
        validate_projected_topology(&projected)?;
        Ok(planned)
    }

    fn finalize_layout_item(
        &mut self,
        item: &PlannedLayoutItem,
        updated: &OutputSummary,
        now: Instant,
    ) {
        self.queue_pending_output_change(item.target_id, updated);
        let prev_hdr = item.prev.hdr_enabled;
        let confirmed_hdr = self.reconcile_display_confirmation(
            item.target_id,
            &item.prev,
            prev_hdr,
            updated,
            item.confirm,
            item.suppress_confirm_popover,
            &item.policy,
            now,
        );
        self.persist_confirmed_monitor(updated, confirmed_hdr);
        if prev_hdr != updated.hdr_enabled {
            self.set_output_hdr_active(item.target_id, updated.hdr_enabled);
            self.notify_color_management_output_changed(item.target_id);
            self.hdr_state_dirty_for_popover = true;
        }
    }

    fn take_planned_confirmations(
        &mut self,
        planned: &[PlannedLayoutItem],
    ) -> Vec<(OutputId, PendingDisplayConfirmation)> {
        planned
            .iter()
            .filter_map(|item| {
                self.pending_display_confirmations
                    .remove(&item.target_id)
                    .map(|conf| (item.target_id, conf))
            })
            .collect()
    }

    fn restore_confirmations_after_rollback(
        &mut self,
        saved: Vec<(OutputId, PendingDisplayConfirmation)>,
    ) {
        let mut restored_any = false;
        for (id, conf) in saved {
            let output_enabled = self.outputs.get(id).is_some_and(|out| out.enabled);
            if output_enabled {
                self.pending_display_confirmations.insert(id, conf);
                restored_any = true;
            } else {
                if let Some(managed) = self.outputs.get_mut(id) {
                    managed.info.hdr_enabled = false;
                    managed.info.hdr_active = false;
                }
                self.queue_hdr_revert_event(conf.output_name, 0, String::new());
                self.hdr_state_dirty_for_popover = true;
            }
        }
        if restored_any {
            self.push_shell_state_snapshot();
        }
    }

    fn execute_layout_plan(
        &mut self,
        planned: &[PlannedLayoutItem],
    ) -> Result<Vec<(usize, OutputSummary)>, String> {
        // Defer confirmation pruning until after the batch commits so a rollback does not drop
        // an active HDR safety countdown or emit a premature revert-cancelled event.
        let saved_confirmations = self.take_planned_confirmations(planned);
        self.output_management.suppress_sync = true;
        let commit_result = apply_batch_with_rollback(planned, |target_id, next| {
            self.reconfigure_output(target_id, next)
        });
        self.output_management.suppress_sync = false;
        self.sync_output_management();
        match commit_result {
            Ok(committed) => {
                for (id, conf) in saved_confirmations {
                    self.pending_display_confirmations.insert(id, conf);
                }
                Ok(committed)
            }
            Err(err) => {
                self.restore_confirmations_after_rollback(saved_confirmations);
                Err(err)
            }
        }
    }

    pub fn apply_monitor_layout(
        &mut self,
        entries: &[MonitorLayoutEntry],
    ) -> Result<Vec<OutputSummary>, String> {
        let planned = self.prepare_layout_plan(entries)?;
        let changes: Vec<_> = planned
            .iter()
            .map(|item| pending_change_from_summary(&item.next))
            .collect();
        if let Err(err) = self.output_management.validate_changes(&changes) {
            for item in &planned {
                if item.policy.hdr == Some(true) {
                    self.queue_hdr_revert_event(item.next.name.clone(), 0, err.clone());
                }
            }
            return Err(err);
        }

        let planned = sort_planned_by_target(planned);
        let committed = self.execute_layout_plan(&planned)?;

        let now = Instant::now();
        let mut updated_outputs = Vec::with_capacity(committed.len());
        for (index, updated) in committed {
            self.finalize_layout_item(&planned[index], &updated, now);
            updated_outputs.push(updated);
        }
        self.sync_output_management();
        Ok(updated_outputs)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;
    use tempfile::TempDir;

    use super::*;
    use crate::monitors::MonitorConfigStore;

    fn make_state_with_pair() -> (
        TempDir,
        Display<KylverState>,
        KylverState,
        OutputId,
        OutputId,
    ) {
        let tmp = TempDir::new().expect("tempdir");
        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-layout-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        state.monitor_store = MonitorConfigStore::load_from_path(tmp.path().join("monitors.toml"));
        state.hdr_store =
            crate::hdr_store::HdrConfigStore::load_from_path(tmp.path().join("hdr.toml"));
        let edp = state.primary_output().expect("primary").id;
        state.outputs.get_mut(edp).expect("edp").info.name = "eDP-1".to_owned();
        state.outputs.get_mut(edp).expect("edp").info.hdr_capable = true;
        let dp = state.add_output(OutputSummary {
            name: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            enabled: true,
            hdr_capable: true,
            ..OutputSummary::default()
        });
        (tmp, display, state, edp, dp)
    }

    fn rotation_entry(name: &str, transform: u8, hdr: Option<bool>) -> MonitorLayoutEntry {
        MonitorLayoutEntry {
            name: name.to_owned(),
            transform: Some(transform),
            hdr,
            suppress_confirm_popover: true,
            ..MonitorLayoutEntry::default()
        }
    }

    #[test]
    fn apply_monitor_layout_validator_failure_leaves_state_and_store_unchanged() {
        let (_tmp, _display, mut state, edp, dp) = make_state_with_pair();
        let validator_calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&validator_calls);
        state
            .output_management
            .set_validator(Some(Box::new(move |changes| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                if changes.iter().any(|c| c.name == "DP-1" && c.transform == 1) {
                    return Err("atomic modeset rejected DP-1".to_owned());
                }
                Ok(())
            })));

        let err = state
            .apply_monitor_layout(&[
                rotation_entry("eDP-1", 1, Some(true)),
                rotation_entry("DP-1", 1, None),
            ])
            .expect_err("batch must fail when validator rejects DP-1");

        assert_eq!(err, "atomic modeset rejected DP-1");
        assert_eq!(validator_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.outputs.get(edp).expect("edp").info.transform, 0);
        assert_eq!(state.outputs.get(dp).expect("dp").info.transform, 0);
        assert!(!state.outputs.get(edp).expect("edp").info.hdr_enabled);
        assert!(!state.pending_display_confirmations.contains_key(&edp));
        assert!(state.monitor_store.get_for_output("eDP-1", None).is_none());
        assert!(state.monitor_store.get_for_output("DP-1", None).is_none());
    }

    #[test]
    fn apply_monitor_layout_rejects_invalid_entry_and_commits_valid_batch() {
        let (_tmp, _display, mut state, edp, dp) = make_state_with_pair();

        let err = state
            .apply_monitor_layout(&[
                rotation_entry("eDP-1", 1, None),
                MonitorLayoutEntry {
                    name: "DP-1".to_owned(),
                    scale_120: Some(999),
                    ..MonitorLayoutEntry::default()
                },
            ])
            .expect_err("invalid scale on second output must reject whole batch");
        assert!(err.contains("scale_120"));
        assert_eq!(state.outputs.get(edp).expect("edp").info.transform, 0);

        let updated = state
            .apply_monitor_layout(&[
                rotation_entry("eDP-1", 1, None),
                rotation_entry("DP-1", 3, None),
            ])
            .expect("valid batch applies together");
        assert_eq!(updated.len(), 2);
        assert_eq!(state.outputs.get(edp).expect("edp").info.transform, 1);
        assert_eq!(state.outputs.get(dp).expect("dp").info.transform, 3);
        assert_eq!(
            state
                .monitor_store
                .get_for_output("eDP-1", None)
                .and_then(|c| c.transform),
            Some(1)
        );
        assert_eq!(
            state
                .monitor_store
                .get_for_output("DP-1", None)
                .and_then(|c| c.transform),
            Some(3)
        );
    }

    #[test]
    fn apply_monitor_layout_rejects_mirror_cycle_and_empty_or_duplicate_batches() {
        let (_tmp, _display, mut state, edp, dp) = make_state_with_pair();

        assert!(state.apply_monitor_layout(&[]).is_err());
        assert!(
            state
                .apply_monitor_layout(&[
                    rotation_entry("eDP-1", 1, None),
                    rotation_entry("eDP-1", 2, None),
                ])
                .is_err()
        );
        let cycle = state.apply_monitor_layout(&[
            MonitorLayoutEntry {
                name: "eDP-1".to_owned(),
                mirror_of: Some("DP-1".to_owned()),
                enabled: Some(true),
                ..MonitorLayoutEntry::default()
            },
            MonitorLayoutEntry {
                name: "DP-1".to_owned(),
                mirror_of: Some("eDP-1".to_owned()),
                enabled: Some(true),
                ..MonitorLayoutEntry::default()
            },
        ]);
        assert!(cycle.is_err());
        assert_eq!(state.outputs.get(edp).expect("edp").info.mirror_of, None);
        assert_eq!(state.outputs.get(dp).expect("dp").info.mirror_of, None);
    }

    #[test]
    fn apply_batch_with_rollback_restores_in_dependency_order_and_reports_failures() {
        let make_item = |id: u32, name: &str, prev_enabled: bool, next_t: u8| PlannedLayoutItem {
            target_id: OutputId(id),
            prev: OutputSummary {
                name: name.to_owned(),
                enabled: prev_enabled,
                transform: 0,
                ..OutputSummary::default()
            },
            next: OutputSummary {
                name: name.to_owned(),
                enabled: true,
                transform: next_t,
                ..OutputSummary::default()
            },
            policy: MonitorPolicyUpdate {
                mirror_of: None,
                enabled: Some(true),
                vrr: None,
                tearing: None,
                hdr: None,
            },
            confirm: false,
            suppress_confirm_popover: true,
        };
        let items = vec![
            make_item(1, "HDMI-1", false, 1),
            make_item(2, "eDP-1", true, 1),
            make_item(3, "DP-1", true, 1),
        ];

        let mut calls = Vec::new();
        let err = apply_batch_with_rollback(&items, |id, summary| {
            calls.push((id.0, summary.transform));
            if id.0 == 3 && summary.transform == 1 {
                return Err("backend rejected DP-1".to_owned());
            }
            if id.0 == 1 && summary.transform == 0 {
                return Err("hdmi stuck".to_owned());
            }
            Ok(summary)
        })
        .expect_err("batch must fail");

        assert_eq!(calls, vec![(1, 1), (2, 1), (3, 1), (2, 0), (1, 0)]);
        assert!(err.contains("backend rejected DP-1"));
        assert!(err.contains("HDMI-1: hdmi stuck"));
    }

    #[test]
    fn execute_layout_plan_rollback_preserves_pending_hdr_confirmation_without_cancel_event() {
        let (_tmp, _display, mut state, edp, dp) = make_state_with_pair();
        state
            .apply_monitor_layout(&[rotation_entry("eDP-1", 0, Some(true))])
            .expect("enable unconfirmed HDR on eDP-1");
        let original = state
            .pending_display_confirmations
            .get(&edp)
            .expect("pending HDR confirmation armed")
            .clone();
        let _ = state.drain_hdr_revert_events();

        let make_disable = |target_id: OutputId| {
            let prev = state.outputs.get(target_id).expect("output").info.clone();
            let mut next = prev.clone();
            next.enabled = false;
            next.hdr_enabled = false;
            next.hdr_active = false;
            PlannedLayoutItem {
                target_id,
                prev,
                next,
                policy: MonitorPolicyUpdate {
                    mirror_of: None,
                    enabled: Some(false),
                    vrr: None,
                    tearing: None,
                    hdr: None,
                },
                confirm: false,
                suppress_confirm_popover: true,
            }
        };
        let mut mirror_invalid = {
            let prev = state.outputs.get(dp).expect("output").info.clone();
            let mut next = prev.clone();
            next.mirror_of = Some("eDP-1".to_owned());
            PlannedLayoutItem {
                target_id: dp,
                prev,
                next,
                policy: MonitorPolicyUpdate {
                    mirror_of: Some("eDP-1".to_owned()),
                    enabled: None,
                    vrr: None,
                    tearing: None,
                    hdr: None,
                },
                confirm: false,
                suppress_confirm_popover: true,
            }
        };
        mirror_invalid.next.enabled = true;
        let planned = vec![make_disable(edp), mirror_invalid];

        let _ = state
            .execute_layout_plan(&planned)
            .expect_err("mirroring disabled output must fail and roll back");

        let edp_info = &state.outputs.get(edp).expect("edp").info;
        assert!(edp_info.enabled);
        assert!(edp_info.hdr_enabled);
        let restored = state
            .pending_display_confirmations
            .get(&edp)
            .expect("pending HDR confirmation must survive rollback");
        assert_eq!(restored.previous, original.previous);
        assert_eq!(restored.deadline, original.deadline);
        assert!(state.drain_hdr_revert_events().is_empty());
    }

    fn mirror_entry(name: &str, mirror_of: &str) -> MonitorLayoutEntry {
        MonitorLayoutEntry {
            name: name.to_owned(),
            mirror_of: Some(mirror_of.to_owned()),
            enabled: Some(true),
            suppress_confirm_popover: true,
            ..MonitorLayoutEntry::default()
        }
    }

    #[test]
    fn apply_monitor_layout_retargets_mirror_chain_regardless_of_input_order() {
        for reverse_order in [false, true] {
            let (_tmp, _display, mut state, edp, dp) = make_state_with_pair();
            let hdmi = state.add_output(OutputSummary {
                name: "HDMI-1".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 120,
                x: 3840,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            });
            state
                .apply_monitor_layout(&[mirror_entry("eDP-1", "DP-1")])
                .expect("seed eDP-1 mirroring DP-1");

            let batch = if reverse_order {
                [
                    mirror_entry("eDP-1", "HDMI-1"),
                    mirror_entry("DP-1", "eDP-1"),
                ]
            } else {
                [
                    mirror_entry("DP-1", "eDP-1"),
                    mirror_entry("eDP-1", "HDMI-1"),
                ]
            };
            state
                .apply_monitor_layout(&batch)
                .expect("acyclic mirror chain retarget must succeed in any order");

            assert_eq!(state.outputs.get(hdmi).expect("hdmi").info.mirror_of, None);
            assert_eq!(
                state
                    .outputs
                    .get(edp)
                    .expect("edp")
                    .info
                    .mirror_of
                    .as_deref(),
                Some("HDMI-1")
            );
            assert_eq!(
                state.outputs.get(dp).expect("dp").info.mirror_of.as_deref(),
                Some("eDP-1")
            );
        }
    }

    #[test]
    fn rollback_applied_items_restores_mirror_targets_before_dependents() {
        let make_mirror_item = |id: u32, name: &str, prev_mirror: Option<&str>| PlannedLayoutItem {
            target_id: OutputId(id),
            prev: OutputSummary {
                name: name.to_owned(),
                enabled: true,
                mirror_of: prev_mirror.map(str::to_owned),
                ..OutputSummary::default()
            },
            next: OutputSummary {
                name: name.to_owned(),
                enabled: true,
                ..OutputSummary::default()
            },
            policy: MonitorPolicyUpdate {
                mirror_of: None,
                enabled: Some(true),
                vrr: None,
                tearing: None,
                hdr: None,
            },
            confirm: false,
            suppress_confirm_popover: true,
        };
        let applied = vec![
            make_mirror_item(1, "eDP-1", Some("DP-1")),
            make_mirror_item(2, "DP-1", Some("HDMI-1")),
            make_mirror_item(3, "HDMI-1", None),
        ];

        let mut restored = Vec::new();
        let failed = rollback_applied_items(&applied, &mut |id, summary| {
            restored.push((id.0, summary.mirror_of.clone()));
            Ok(summary)
        });

        assert!(failed.is_empty());
        assert_eq!(
            restored,
            vec![
                (3, None),
                (2, Some("HDMI-1".to_owned())),
                (1, Some("DP-1".to_owned())),
            ]
        );
    }
}
