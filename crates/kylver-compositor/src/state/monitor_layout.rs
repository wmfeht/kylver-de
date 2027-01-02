// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use kylver_core::OutputId;
use kylver_core::display_transaction::{DisplayEdit, DisplayTopology};
use kylver_protocol::ipc::{MonitorLayoutEntry, OutputSummary};
use tracing::warn;

use super::KylverState;
use super::display_transaction::{pending_change_from_summary, topology_from_summary};
use super::monitor_config::{MonitorModeUpdate, MonitorPolicyUpdate};

struct PlannedLayoutItem {
    target_id: OutputId,
    prev: OutputSummary,
    next: OutputSummary,
    edit: DisplayEdit,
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

fn topological_layout_order(
    items: &[PlannedLayoutItem],
    summary: impl Fn(&PlannedLayoutItem) -> &OutputSummary,
) -> Vec<usize> {
    let topology: DisplayTopology<_> = items
        .iter()
        .map(|item| (item.target_id, topology_from_summary(summary(item))))
        .collect();
    let ids = items.iter().map(|item| item.target_id).collect();
    topology
        .diff(&topology, &ids)
        .iter()
        .filter_map(|change| items.iter().position(|item| item.target_id == change.id))
        .collect()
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
            edit: policy.edit(target_id, entry.confirm, entry.suppress_confirm_popover),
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

    fn execute_layout_plan(
        &mut self,
        planned: &[PlannedLayoutItem],
    ) -> Result<Vec<(usize, OutputSummary)>, String> {
        self.output_management.suppress_sync = true;
        let commit_result = self.with_display_batch(|state| {
            apply_batch_with_rollback(planned, |target_id, next| {
                state.reconfigure_output(target_id, next)
            })
        });
        self.output_management.suppress_sync = false;
        self.sync_output_management();
        if commit_result.is_err() {
            self.observe_staged_display_topology();
        }
        commit_result
    }

    pub fn apply_monitor_layout(
        &mut self,
        entries: &[MonitorLayoutEntry],
    ) -> Result<Vec<OutputSummary>, String> {
        self.observe_display_topology();
        let planned = self.prepare_layout_plan(entries)?;
        let changes: Vec<_> = planned
            .iter()
            .map(|item| pending_change_from_summary(&item.next))
            .collect();
        if let Err(err) = self.output_management.validate_changes(&changes) {
            for item in &planned {
                if item.edit.hdr == Some(true) {
                    self.queue_hdr_revert_error(&item.next.name, &err);
                }
            }
            return Err(err);
        }

        let planned = sort_planned_by_target(planned);
        let committed = self.execute_layout_plan(&planned)?;
        self.submit_display_edits(planned.iter().map(|item| item.edit).collect());
        self.sync_output_management();
        Ok(committed.into_iter().map(|(_, updated)| updated).collect())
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
        assert!(!state.display_transaction().is_awaiting(edp));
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
            edit: DisplayEdit::implicit(OutputId(id)),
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
        let original = state.display_transaction().clone();
        assert!(original.is_awaiting(edp), "pending HDR confirmation armed");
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
                edit: DisplayEdit::implicit(target_id),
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
                edit: DisplayEdit::implicit(dp),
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
        assert_eq!(state.display_transaction(), &original);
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
            edit: DisplayEdit::implicit(OutputId(id)),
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

    fn stage_mixed_batch(state: &mut KylverState) {
        let _ = state
            .apply_monitor_layout(&[
                rotation_entry("eDP-1", 1, None),
                rotation_entry("DP-1", 0, Some(true)),
            ])
            .expect("stage batch");
        while state.take_pending_output_change().is_some() {}
        let _ = state.drain_hdr_revert_events();
    }

    #[test]
    fn timeout_rolls_back_the_whole_layout_batch() {
        let (_tmp, _display, mut state, edp, dp) = make_state_with_pair();
        stage_mixed_batch(&mut state);
        let saved = state.monitor_store.get("eDP-1").expect("saved");
        assert_eq!(saved.transform, Some(0));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(16);
        let reverted = state.tick_display_confirmations(deadline);
        assert_eq!(reverted, vec![(dp, "DP-1".to_owned())]);
        assert_eq!(state.outputs.get(edp).expect("edp").info.transform, 0);
        assert!(!state.outputs.get(dp).expect("dp").info.hdr_enabled);
        let pending = state.take_pending_output_change().expect("rollback change");
        assert_eq!((pending.name.as_str(), pending.transform), ("eDP-1", 0));
    }

    #[test]
    fn confirm_and_revert_accept_per_output_follow_ups() {
        let (_tmp, _display, mut state, edp, dp) = make_state_with_pair();
        let both = [
            rotation_entry("eDP-1", 0, Some(true)),
            rotation_entry("DP-1", 0, Some(true)),
        ];
        let _ = state.apply_monitor_layout(&both).expect("stage");
        let _ = state.revert_output_hdr("DP-1").expect("revert dp");
        let _ = state.revert_output_hdr("eDP-1").expect("revert edp");
        assert!(!state.outputs.get(edp).expect("edp").info.hdr_enabled);

        let _ = state.apply_monitor_layout(&both).expect("stage again");
        let _ = state.confirm_output_hdr("DP-1").expect("confirm dp");
        let _ = state.confirm_output_hdr("eDP-1").expect("confirm edp");
        assert!(state.outputs.get(dp).expect("dp").info.hdr_enabled);
        assert!(state.monitor_store.get("eDP-1").expect("saved").hdr);
    }

    #[test]
    fn hotplug_mid_confirmation_rolls_back_and_notifies() {
        let (_tmp, _display, mut state, edp, dp) = make_state_with_pair();
        stage_mixed_batch(&mut state);
        let _ = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            width: 1920,
            height: 1080,
            x: 3840,
            enabled: true,
            ..OutputSummary::default()
        });
        assert_eq!(state.outputs.get(edp).expect("edp").info.transform, 0);
        assert!(
            state
                .hdr_revert_remaining_secs(dp, std::time::Instant::now())
                .is_none()
        );
        let events = state.drain_hdr_revert_events();
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].0.as_str(), events[0].1), ("DP-1", 0));
        assert!(!events[0].2.is_empty());

        stage_mixed_batch(&mut state);
        let _ = state.remove_output(dp);
        assert_eq!(state.outputs.get(edp).expect("edp").info.transform, 0);
        assert_eq!(state.drain_hdr_revert_events()[0].0, "DP-1");
    }

    #[test]
    fn capability_loss_mid_countdown_persists_committed_fields() {
        let (_tmp, _display, mut state, edp, _dp) = make_state_with_pair();
        let _ = state
            .apply_monitor_layout(&[MonitorLayoutEntry {
                confirm: true,
                ..rotation_entry("eDP-1", 0, Some(true))
            }])
            .expect("confirmed HDR");
        stage_mixed_batch(&mut state);
        assert!(state.set_output_hdr_capable(edp, false));
        assert_eq!(state.outputs.get(edp).expect("edp").info.transform, 1);
        let saved = state.monitor_store.get("eDP-1").expect("saved");
        assert_eq!((saved.transform, saved.hdr), (Some(0), false));
    }

    #[test]
    fn inactive_session_holds_the_countdown() {
        let (_tmp, _display, mut state, _edp, dp) = make_state_with_pair();
        stage_mixed_batch(&mut state);
        let now = std::time::Instant::now();
        state.set_display_session_active(false, now);
        let later = now + std::time::Duration::from_secs(120);
        assert!(state.tick_display_confirmations(later).is_empty());
        assert!(state.confirm_output_hdr("DP-1").is_err());
        state.set_display_session_active(true, later);
        assert!(state.tick_display_confirmations(later).is_empty());
        assert!(state.hdr_revert_remaining_secs(dp, later).is_some());
        let _ = state
            .confirm_output_hdr("DP-1")
            .expect("confirm after resume");
    }

    #[test]
    fn clamshell_leaves_staged_topology_untouched() {
        use kylver_core::{Action, DesiredOutputPower, LidStateSource};

        let (_tmp, _display, mut state, edp, _dp) = make_state_with_pair();
        stage_mixed_batch(&mut state);
        let before = state.display_transaction().clone();
        state.dispatch(Action::UpdateLidState {
            source: LidStateSource::LogindSignal,
            closed: true,
        });
        assert_eq!(
            state.core.desired_output_power(edp),
            Some(DesiredOutputPower::ClamshellDisabled)
        );
        assert_eq!(state.display_transaction(), &before);
        assert_eq!(
            before.effective().desired_power(edp, state.core.power()),
            state.core.desired_output_power(edp)
        );
    }
}
